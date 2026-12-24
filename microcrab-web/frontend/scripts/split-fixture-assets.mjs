// Offline browser fixture. No application instance, credentials or public asset replacement.
import { createHash } from 'node:crypto';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { basename, resolve, join } from 'node:path';
import { buildSync } from 'esbuild';
import { gzipSync } from 'node:zlib';

const install = resolve(process.argv[2]);
const host = resolve(import.meta.dirname, '../../../crates/hosts/browser');
const loader = readFileSync(join(host, 'split/installation.mjs'));
const current = readFileSync(join(install, 'current.json'));
const { hash } = JSON.parse(current);
assert.match(hash, /^[a-f0-9]{64}$/);
const root = '/' + hash + '/';
const assets = new Map([
  ['/', Buffer.from('<!doctype html><body>')],
  ['/installation.mjs', loader],
  ['/current.json', current],
  ['/realm.html', readFileSync(join(host, 'browser/realm.html'))],
]);
const compressed = bytes => gzipSync(bytes, {level: 9}).length;
// Exercise the actual trusted entry. Count the entire existing Web transport
// graph (including its translations) as well as all served light-tier bytes.
function bundle(entry) {
  const result = buildSync({ absWorkingDir: resolve(import.meta.dirname, '..'),
    entryPoints: [entry], bundle: true, write: false, format: 'esm', platform: 'browser',
    metafile: true, legalComments: 'inline' });
  assert.equal(result.outputFiles.length, 1);
  return result.outputFiles[0].contents;
}
const trusted = bundle(join(host, 'split/start.mjs'));
// Keep the conservative standalone size charge, but run the same generated
// Host module as the client. Two independent bundles create two OPFS owner
// maps in one tab and turn a valid Settings request into lock contention.
// Keep the real dynamic import and charge every static chunk to startup.
const clientDir = resolve(import.meta.dirname, '../src/client');
const client = buildSync({
  stdin: { contents: 'export * from "./browser-host"; export * from "./http-transport"; export * from "./wisp-config";',
    resolveDir: clientDir, loader: 'ts' },
  bundle: true, write: false, format: 'esm', platform: 'browser', splitting: true,
  entryNames: 'transport', outdir: 'fixture', outExtension: {'.js': '.mjs'}, legalComments: 'inline',
});
const sizes = { trusted: compressed(trusted) };
for (const file of client.outputFiles) {
  const name = basename(file.path);
  assets.set('/' + name, Buffer.from(file.contents));
  if (!name.startsWith('wisp-http-')) sizes[name] = compressed(file.contents);
}
const starts = [...assets.keys()].filter(path => /^\/start-[\w-]+\.mjs$/.test(path));
assert.equal(starts.length, 1);
assets.set('/start.mjs', Buffer.from('export * from "' + starts[0] + '";'));
const transport = assets.get('/transport.mjs');
for (const tier of ['light','python']) {
  const manifest = readFileSync(join(install, hash, tier + '.json'));
  assets.set(root + tier + '.json', manifest);
  for (const { path } of JSON.parse(manifest).files) {
    assert.match(path, /^(light|pyodide)\/[a-zA-Z0-9_-][a-zA-Z0-9_.-]+$/);
    const data = readFileSync(join(install, hash, path));
    assets.set(root + path, data);
    if (tier === 'light') sizes[path] = compressed(data);
  }
}
const total = Object.values(sizes).reduce((sum, size) => sum + size, 0);
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
export const measurement = { hash, trusted: sha(trusted), transport: sha(transport), sizes, total };
assert.ok(total < 1_000_000);

export { assets, hash };

export async function fixtureContext(browser) {
  const context = await browser.newContext();
  const origin = 'https://fixture.invalid';
  const requests = [];
  await context.route('**/*', async route => {
    const url = new URL(route.request().url());
    requests.push(url.pathname);
    const body = assets.get(url.pathname);
    if (url.origin !== origin || !body) return route.abort();
    const contentType = url.pathname.endsWith('.mjs') ? 'text/javascript' :
      url.pathname === '/' || url.pathname.endsWith('.html') ? 'text/html' : 'application/octet-stream';
    await route.fulfill({ body, contentType });
  });
  return { context, origin, requests };
}
