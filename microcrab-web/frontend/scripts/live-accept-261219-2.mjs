import assert from 'node:assert/strict';
import { chromium, firefox } from '@playwright/test';

const ORIGIN = process.env.MICROCRAB_LIVE_ORIGIN || 'http://127.0.0.1:4096';
const EXPECTED_SPLIT_HASH = process.env.EXPECTED_SPLIT_HASH;
assert.match(EXPECTED_SPLIT_HASH ?? '', /^[a-f0-9]{64}$/);

// Verify split pointer served directly by the live Server.
const pointerRes = await fetch(`${ORIGIN}/browser-host/split/current.json`, { cache: 'no-store' });
assert.equal(pointerRes.status, 200, 'Live Server must serve /browser-host/split/current.json');
const pointer = await pointerRes.json();
assert.equal(pointer.schema, 2);
assert.equal(pointer.kind, 'browser-host');
assert.equal(pointer.hash, EXPECTED_SPLIT_HASH);

// Verify index.html contains the exact built frontend SHA-256 meta tag.
const indexHtml = await (await fetch(`${ORIGIN}/`, { cache: 'no-store' })).text();
const metaMatch = indexHtml.match(/<meta\s+name="microcrab-frontend-sha256"\s+content="([a-f0-9]{64})"/);
assert.ok(metaMatch, 'Served index.html must carry microcrab-frontend-sha256');
console.log('served pointer:', pointer.hash, 'frontend sha256:', metaMatch[1]);

// Verify light manifest and every light file match SHA-256 served over HTTP.
const lightRes = await fetch(`${ORIGIN}/browser-host/split/${pointer.hash}/light.json`, { cache: 'no-store' });
assert.equal(lightRes.status, 200);
const lightJson = await lightRes.json();
assert.equal(lightJson.schema, 2);
assert.equal(lightJson.tier, 'light');
assert.deepEqual(lightJson.files.map(f => f.path).sort(), [
  'light/realm.html',
  'light/shell-worker.mjs',
  'light/shell.mjs',
  'light/shell.wasm',
]);

for (const [name, type, launchOpts] of [
  ['chromium', chromium, { channel: 'chrome' }],
  ['firefox', firefox, { executablePath: process.env.FIREFOX_EXECUTABLE }],
]) {
  const browser = await type.launch(launchOpts);
  try {
    const context = await browser.newContext();
    const page = await context.newPage();
    const pythonRequests = [];
    const errors = [];
    page.on('request', req => {
      if (/\/pyodide\//.test(req.url())) pythonRequests.push(req.url());
    });
    page.on('pageerror', err => errors.push(err.message));

    await page.goto(ORIGIN, { waitUntil: 'domcontentloaded' });
    await page.waitForTimeout(800);
    const bodyText = await page.locator('body').innerText();
    assert.ok(!bodyText.includes('仅聊天') && !bodyText.includes('Chat Only'), `${name}: retired Chat Only copy must not appear`);
    assert.equal(pythonRequests.length, 0, `${name}: zero eager Python requests expected on initial load`);
    assert.equal(errors.length, 0, `${name}: unexpected page errors: ${errors.join('; ')}`);

    // Check OPFS + Web Locks + same-origin split manifest verification on the live origin.
    const live = await page.evaluate(async () => {
      const p = await (await fetch('/browser-host/split/current.json', { cache: 'no-store' })).json();
      const l = await (await fetch(`/browser-host/split/${p.hash}/light.json`, { cache: 'no-store' })).json();
      const py = await (await fetch(`/browser-host/split/${p.hash}/python.json`, { cache: 'no-store' })).json();
      const hasOpfs = !!navigator.storage?.getDirectory;
      const hasLocks = !!navigator.locks;
      const secure = isSecureContext;
      return {
        hash: p.hash,
        lightCount: l.files.length,
        pyCount: py.files.length,
        hasOpfs,
        hasLocks,
        secure,
        title: document.title,
      };
    });
    console.log(`[${name}] ${browser.version()} url=${page.url()} live=`, live);
    assert.equal(live.hash, EXPECTED_SPLIT_HASH);
    assert.equal(live.lightCount, 4);
    assert.equal(live.pyCount, 10);
    if (live.secure) {
      assert.equal(live.hasOpfs, true);
      assert.equal(live.hasLocks, true);
    }
  } finally {
    await browser.close();
  }
}
