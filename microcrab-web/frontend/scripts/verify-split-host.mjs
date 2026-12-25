import { chromium, firefox } from '@playwright/test';
import assert from 'node:assert/strict';
import { verifyNetwork } from './host-network-fixture.mjs';
import { verifyWorkspace } from './shared-workspace-fixture.mjs';
import { assets, fixtureContext, hash, measurement } from './split-fixture-assets.mjs';

console.log(measurement);
for (const type of [chromium, firefox]) {
  const browser = await type.launch(type === chromium ? { channel: 'chrome' } :
    { executablePath: process.env.FIREFOX_EXECUTABLE });
  try {
    const { context, origin, requests } = await fixtureContext(browser);
    const page = await context.newPage();
    await page.goto(origin);
    const result = await page.evaluate(async () => {
      const { openInstallation } = await import('/installation.mjs');
      const handle = await openInstallation('/current.json');

      async function run(files, entry, code) {
        const frame = document.createElement('iframe');
        frame.sandbox.add('allow-scripts');
        if ('credentialless' in frame) frame.credentialless = true;
        frame.src = '/realm.html#' + encodeURIComponent(JSON.stringify({ origins: null, backend: location.origin }));
        const { port1, port2 } = new MessageChannel();
        frame.onload = () => frame.contentWindow.postMessage({}, '*', [port2]);
        const source = 'delete WebAssembly.Suspending; delete WebAssembly.promising;\n' +
          'onmessage = async ({data: files}) => {try {\n' +
          'const url = URL.createObjectURL(new Blob([files.get("' + entry + '")], {type:"text/javascript"}));\n' +
          'const api = await import(url); URL.revokeObjectURL(url);\n' + code +
          '\n} catch(error) {postMessage({ type:"failed", message: String(error) })}}';
        let timer;
        try {
          return await new Promise((accept, reject) => {
            timer = setTimeout(() => reject(Error('Worker timeout ' + entry)), 30000);
            let result;
            port1.onmessage = ({data}) => {
              if (data.type === 'realm_ready') port1.postMessage({type:'start', source, boot:files});
              else if (data.type === 'terminated') accept(result);
              else if (data.type === 'failed') reject(Error(data.message));
              else {
                result = data;
                port1.postMessage({type:'terminate', nonce:entry});
              }
            };
            document.body.append(frame);
          });
        } finally {
          clearTimeout(timer);
          port1.close();
          frame.remove();
        }
      }

      const light = await run(await handle.light(), 'light/shell.mjs', [
        'const calls = []; let busy = false;',
        'const command = await api.createShell(files.get("light/shell.wasm"), async req => {',
        '  calls.push([req.kind,req.cwd ?? ""]);',
        '  try { await command({Run:{input:"echo nested"}}) } catch(e) {busy = /already in progress/.test(e.message)}',
        '  return {status:req.kind==="http"?200:0, body:new Uint8Array([255,0,10])};',
        '}, 100000);',
        'const run = input => command({Run:{input}});',
        'await run("echo python && false && python -V");',
        'await run("mkdir work && cd work");',
        'const errors = [];',
        'for (const input of ["cd ../missing", "touch file && cd file", "ln -s /work /link", "cd /link"])',
        '  errors.push((await run(input)).at(-1).Exit);',
        'const events = await run("curl https://example.invalid && python3 -V");',
        'const root = await run("cd ../../../../ && pwd");',
        'postMessage({calls,busy,errors,events,root});',
      ].join('\n'));
      const eager = performance.getEntriesByType('resource').filter(e => /pyodide|python/.test(e.name)).length;
      const python = await run(await handle.python(), 'pyodide/python.mjs', [
        'const py = await api.loadPython(files);',
        'await py.loadPackage(["packaging","micropip","numpy"]);',
        'const value = py.runPython("import numpy, packaging, micropip\\nint(numpy.arange(5).sum())");',
        'postMessage({version:py.version,value});',
      ].join('\n'));
      return { hash: handle.hash, light, eager, python };
    });
    assert.equal(result.hash, hash);
    assert.equal(result.eager, 0);
    assert.deepEqual(result.light.calls, [['http',''],['python','/work']]);
    assert.ok(result.light.busy);
    assert.deepEqual(result.light.errors, [1,1,1,1]);
    assert.deepEqual(result.light.root[0].Stdout, [47,10]);
    assert.deepEqual(result.light.events.flatMap(e => e.Stdout ?? []), [255,0,10,255,0,10]);
    assert.deepEqual(result.python, {version:'0.29.3',value:10});
    assert.equal(requests.filter(p => p === '/current.json').length, 1);
    assert.ok(requests.every(path => assets.has(path)));
    requests.length = 0;
    await verifyWorkspace(context, origin);
    assert.ok(requests.every(path => assets.has(path) && !/python|pyodide/.test(path)));
    assert.ok(!requests.some(p => p.startsWith('/wisp-http-')));
    await verifyNetwork(context, origin);
    if (process.env.MICROCRAB_TEST_WISP_HTTPS === '1') {
      const { verifyHttps } = await import('./host-https-fixture.mjs');
      await verifyHttps(context, origin);
    }
    assert.ok(requests.some(p => p.startsWith('/wisp-http-')));
    console.log(type.name(), browser.version(), 'passed', result.python);
  } finally {
    await browser.close();
  }
}
