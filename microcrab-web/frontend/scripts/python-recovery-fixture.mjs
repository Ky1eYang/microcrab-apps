// Disposable origins only. Exercise the corrective gates in plan 261219-2.
import assert from 'node:assert/strict';
import { routeWispPeer } from '../tests/wisp-peer-fixture.ts';
import { setup } from './shared-workspace-fixture.mjs';

export async function verifyPythonRecovery(context, origin) {
  const page = await context.newPage();
  const hits = [];
  const { connections, wispBaseUrl } = await routeWispPeer(page, 0);
  await page.route('https://probe.invalid/**', async route => {
    hits.push(route.request().method());
    await route.fulfill({ body:'python-broker', headers:{ 'Access-Control-Allow-Origin':'*' } });
  });
  await setup(page, origin);
  try {
    const data = await page.evaluate(async () => {
      const h = await openHost('batch');
      await shell('batch', `python -c "open('a','wb').write(b'x'*2200000); open('b','wb').write(b'x'*2200000)" && echo z >> a`);
      await h.close();
      const reopened = await openHost('batch');
      const a = await read('batch','a'), b = await read('batch','b');
      await reopened.close();
      return [a === 'x'.repeat(2200000) + 'z\n', b === 'x'.repeat(2200000)];
    });
    assert.deepEqual(data, [true,true], 'R1 complete, reopened file contents');

    const delayed = await page.evaluate(async () => {
      const h = await openHost('kill','kill-owner');
      const delay = ms => new Promise(resolve => setTimeout(resolve,ms));
      const gate = Promise.withResolvers();
      let pending;
      try {
        const launch = await call('kill','shell_launch',{
          command:`python -c "import asyncio; await asyncio.sleep(10)"`, output_bytes:65536,
        });
        const deadline = performance.now() + 60000;
        while (!h.pythonPool.active) {
          if (performance.now() > deadline) throw Error('Python Worker did not start');
          await delay(10);
        }
        const worker = h.pythonPool.active;
        const terminate = worker.terminate.bind(worker);
        let started = false;
        worker.terminate = async () => { started = true; await gate.promise; await terminate(); };
        pending = call('kill','process_kill',launch);
        const early = await Promise.race([pending.then(() => true),delay(800).then(() => false)]);
        const held = started && !early && worker.frame.isConnected && !!h.workspace.owner.shell;
        gate.resolve();
        await pending;
        return [held, !worker.frame.isConnected, !h.workspace.owner.shell];
      } finally { gate.resolve(); try { await pending; } finally { await h.close(); } }
    });
    assert.deepEqual(delayed,[true,true,true], 'R3 release follows termination');

    const packages = await page.evaluate(async () => {
      // Build local pure wheels with the existing STORE ZIP writer.
      async function wheel(name, requires) {
        const builder = await openHost('builder',name);
        const ws = builder.workspace;
        const dir = name + '-1.0.dist-info';
        const entries = {
          [name + '/__init__.py']:'answer = 42\n',
          [dir + '/METADATA']:'Metadata-Version: 2.1\nName: ' + name + '\nVersion: 1.0\n' + requires + '\n',
          [dir + '/WHEEL']:'Wheel-Version: 1.0\nGenerator: fixture\nRoot-Is-Purelib: true\nTag: py3-none-any\n',
        };
        const record = dir + '/RECORD';
        entries[record] = [...Object.keys(entries), record].map(file => file + ',,\n').join('');
        for (const path of [name,dir]) await ws.write(path,new Uint8Array(),'missing','directory');
        for (const [path,body] of Object.entries(entries))
          await ws.write(path,new TextEncoder().encode(body),'missing');
        const archive = await ws.exportZip();
        await builder.close();
        return archive;
      }
      const h = await openHost('install');
      const good = 'localfixture-1.0-py3-none-any.whl';
      const bad = 'incomplete-1.0-py3-none-any.whl';
      await h.workspace.write(good,await wheel('localfixture',''),'missing');
      await h.workspace.write(bad,await wheel('incomplete','Requires-Dist: missingfixture==1.0\n'),'missing');
      let missing = false;
      try { await shell('install','pip install ' + bad); }
      catch (error) { missing = error.message.includes('missingfixture'); }
      const before = (await h.workspace.stats()).pyEnvCount;
      await shell('install','pip install ' + good);
      const sibling = await openHost('sibling');
      const shared = sibling.pythonPool === h.pythonPool;
      await sibling.close();
      // Simulate interruption between OPFS close and publishing the wheel pointer.
      const orphan = 'pywhl-' + crypto.randomUUID();
      await h.workspace.owner.dir.getFileHandle(orphan,{ create:true });
      await h.close();
      const fresh = await openHost('install');
      const answer = await shell('install','python -c "import localfixture;print(localfixture.answer)"');
      const ws = fresh.workspace;
      try {
        await ws.owner.dir.getFileHandle(orphan);
        throw Error('Unreferenced wheel survived reopening');
      } catch (error) { if (error.name !== 'NotFoundError') throw error; }
      const snapshot = await ws.pyEnv();
      const row = snapshot.packages[0];
      const write = await (await ws.owner.dir.getFileHandle(row.object)).createWritable();
      row.data[0] ^= 1;
      await write.write(row.data);
      await write.close();
      let corrupt = false;
      try { await ws.pyEnv(); } catch (error) { corrupt = /digest mismatch/.test(error.message); }
      await fresh.close();
      return { shared, missing, before, answer:answer.trim(), corrupt, generation:snapshot.generation };
    });
    assert.deepEqual(packages, { shared:true, missing:true, before:0, answer:'42', corrupt:true, generation:1 });

    const reset = await page.evaluate(async () => {
      const api = await import('/transport.mjs');
      const stats = async () => {
        const s = await api.readBrowserSandboxStats(location.origin,'alice');
        return [s.workspaceCount,s.pyEnvCount,s.pyEnvGeneration];
      };
      const sibling = await openHost('retained');
      const stale = sibling.workspace;
      const before = await stats();
      // Fault inside the transaction after preparing the first logical clear.
      const remove = IDBObjectStore.prototype.delete;
      IDBObjectStore.prototype.delete = function (...args) {
        if (this.name === 'pyenv') throw Error('injected reset failure');
        return remove.apply(this,args);
      };
      let failed = false;
      try { await api.runBrowserSandboxCleanup(location.origin,'alice','full'); }
      catch (error) { failed = /injected reset failure/.test(error.message); }
      finally { IDBObjectStore.prototype.delete = remove; }
      const untouched = await stats();
      await api.runBrowserSandboxCleanup(location.origin,'alice','full');
      const after = await stats();
      try {
        let pong;
        await sibling.handle({ kind:'ping', lease_generation:sibling.lease }, stale.scope,
          frame => { pong = frame.kind; });
        if (pong !== 'pong' || sibling.workspace !== stale) throw Error('Heartbeat changed the mount');
        const output = await shell('retained','echo renewed');
        if (output.trim() !== 'renewed' || sibling.workspace === stale || !stale.closed)
          throw Error('Validated request did not replace the stale attachment');
      } finally { await sibling.close(); }
      return { before, failed, untouched, after };
    });
    assert.ok(reset.before[0] > 0 && reset.before[1] === 1 && reset.failed);
    assert.deepEqual(reset.untouched,reset.before);
    assert.deepEqual(reset.after,[0,0,2]);

    const http = await page.evaluate(async base => {
      const api = await import('/transport.mjs');
      const h = await openHost('http');
      const command = `python -c "from pyodide.http import pyfetch; r=await pyfetch('https://probe.invalid/python',method='POST',body='fixture'); print(await r.string())"`;
      try {
        const output = await shell('http',command);
        const failures = [];
        for (const version of ['1','2']) {
          api.saveWispConfig(base + 'v' + version + '-open', version);
          try { await shell('http',command); }
          catch (error) { failures.push(error.message.includes('Wisp')); }
        }
        return [output.trim(),failures];
      } finally { api.clearWispConfig(); await h.close(); }
    }, wispBaseUrl);
    assert.deepEqual(http,['python-broker',[true,true]]);
    assert.deepEqual(hits,['POST']);
    assert.deepEqual(connections.map(c => [c.mode,c.connects.map(x => x.host)]),
      [['v1-open',['probe.invalid']],['v2-open',['probe.invalid']]]);
  } finally {
    await page.close();
  }
}
