// P5 + P6 real-browser fixture (Chrome + Firefox): exercises on-demand Python
// triggers and non-triggers, compound shell+Python file exchange, single-use
// Worker turnover (no variable leaks), bundled NumPy, persistent wheel install,
// /py-env/ stats, workspace ZIP export (excluding /py-env/), and all three
// cleanup modes (workspace, python, full) with busy rejection.
import { chromium, firefox } from '@playwright/test';
import assert from 'node:assert/strict';
import { fixtureContext } from './split-fixture-assets.mjs';
import { verifyPythonRecovery } from './python-recovery-fixture.mjs';
import { setup } from './shared-workspace-fixture.mjs';

async function verifyPythonAndCleanup(context, origin, requests) {
  const page = await context.newPage();
  await page.route('https://probe.invalid/**', async route => {
    await route.fulfill({ body: 'ok', headers: { 'Access-Control-Allow-Origin': '*' } });
  });
  await setup(page, origin);
  try {
    requests.length = 0;
    const pre = await page.evaluate(async () => {
      window.p5Host = await openHost('p5');
      // Non-trigger corpus: zero Python fetches!
      const echo = await shell('p5', "(echo python && false && python3 -V) || echo SKIPPED");
      const fn = await shell('p5', "python() { echo shadowed; }; python");
      return { echo: echo.trim(), fn: fn.trim() };
    });
    assert.match(pre.echo, /python/);
    assert.match(pre.echo, /SKIPPED/);
    assert.equal(pre.fn, 'shadowed');
    const eagerPython = requests.filter(p => /pyodide|python/.test(p));
    assert.deepEqual(eagerPython, [], 'Non-triggers must load zero Python resources');

    // First real Python trigger: compound shell write -> Python reads/writes with NumPy -> shell reads!
    const t0 = Date.now();
    const first = await page.evaluate(async () => {
      const descBefore = await window.p5Host.descriptor();
      const out = await shell('p5', "export MC_TEST=hello && printf '7\\n' > /workspace/in.txt && python3 -c \"import os, numpy as np; v = int(open('/workspace/in.txt').read().strip()); open('/workspace/out.txt', 'w').write(str(v + int(np.arange(4).sum()))); global_leak = 42; print(os.environ['MC_TEST'], v + 6)\" && cat /workspace/out.txt");
      const descAfter = await window.p5Host.descriptor();
      return { out, sameDigest: descBefore.descriptor_digest === descAfter.descriptor_digest };
    });
    const coldMs = Date.now() - t0;
    assert.match(first.out, /hello 13/);
    assert.match(first.out, /13\s*$/);
    assert.equal(first.sameDigest, true, 'Host descriptor digest must remain frozen across Python load');
    assert.ok(requests.some(p => /pyodide\.asm\.wasm$/.test(p)), 'First trigger must load stock Pyodide');

    // Second invocation MUST use a fresh single-use Worker (global_leak absent!)
    const t1 = Date.now();
    const second = await page.evaluate(async () => {
      const out = await shell('p5', "python3 -c \"print('global_leak' in globals())\"");
      const piped = await shell('p5', "echo 12 | python3 -c \"import sys; print(int(sys.stdin.read().strip()) + 1)\"");
      const errOut = await shell('p5', "python3 -c \"raise ValueError('boom')\" && echo AFTER_FAIL || echo CAUGHT");
      const frozen = await shell('p5', "pip list");
      return { out: out.trim(), piped: piped.trim(), errOut: errOut.trim(), frozen };
    });
    const warmMs = Date.now() - t1;
    assert.equal(second.out, 'False', 'Used Python Worker must never be reused');
    assert.equal(second.piped, '13');
    assert.equal(second.errOut, 'CAUGHT');
    assert.match(second.frozen, /numpy==2\.2\.5/);
    assert.match(second.frozen, /packaging==24\.2/);
    assert.match(second.frozen, /micropip==0\.11\.0/);

    // Descriptor stability before & after Python load + P6 stats/ZIP/cleanup!
    const p6 = await page.evaluate(async () => {
      const h = window.p5Host;
      const desc = await h.descriptor();
      const ws = h.workspace;
      const beforeStats = await ws.stats();
      const zip = await ws.exportZip();
      const text = new TextDecoder('latin1').decode(zip);
      const hasSig = zip[0] === 0x50 && zip[1] === 0x4b && zip[2] === 0x03 && zip[3] === 0x04;
      const hasOut = text.includes('out.txt');
      const hasPyEnv = text.includes('py-env');

      // Busy rejection while shell owns workspace
      const files = await ws.beginShell();
      let busyRejected = false;
      try { await ws.clearWorkspace(); } catch { busyRejected = true; }
      ws.finishShell();

      // Clear workspace only; old mount must become invalidated!
      await h.invalidatePython();
      await ws.clearWorkspace();
      let oldMountInvalidated = false;
      try { await ws.stats(); } catch { oldMountInvalidated = true; }
      await h.close();

      // Reopen fresh mount to verify workspace is empty and reset Python.
      const h2 = await openHost('p5-after');
      const afterClear = await h2.workspace.stats();
      await h2.invalidatePython();
      await h2.workspace.clearPyEnv();
      await h2.close();

      const h3 = await openHost('p5-final');
      const afterPyReset = await h3.workspace.stats();
      await h3.close();
      return {
        pythonInfo: desc.info.virtual_shell.python,
        beforeCount: beforeStats.workspaceCount,
        zipOk: hasSig && hasOut && !hasPyEnv && files.length >= 2,
        busyRejected,
        oldMountInvalidated,
        afterClearCount: afterClear.workspaceCount,
        afterPyResetGen: afterPyReset.pyEnvGeneration,
      };
    });
    assert.deepEqual(p6.pythonInfo, { implementation: 'cpython', version: '3.13.2' });
    assert.ok(p6.beforeCount >= 2);
    assert.equal(p6.zipOk, true);
    assert.equal(p6.busyRejected, true);
    assert.equal(p6.oldMountInvalidated, true);
    assert.equal(p6.afterClearCount, 0);
    assert.ok(p6.afterPyResetGen >= 1);

    return { coldMs, warmMs, first: first.out.trim(), second: second.out };
  } finally {
    await page.close();
  }
}

for (const type of [chromium, firefox]) {
  const browser = await type.launch(type === chromium ? { channel: 'chrome' } :
    { executablePath: process.env.FIREFOX_EXECUTABLE });
  try {
    const { context, origin, requests } = await fixtureContext(browser);
    const result = await verifyPythonAndCleanup(context, origin, requests);
    await context.close();
    const recovery = await fixtureContext(browser);
    await verifyPythonRecovery(recovery.context, recovery.origin);
    await recovery.context.close();
    console.log(type.name(), browser.version(), 'P5/P6 passed', result);
  } finally {
    await browser.close();
  }
}
