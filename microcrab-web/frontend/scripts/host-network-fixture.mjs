import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { routeWispPeer } from '../tests/wisp-peer-fixture.ts';
import { setup } from './shared-workspace-fixture.mjs';

export async function verifyNetwork(context, origin) {
  const page = await context.newPage();
  const direct = [], upstream = [];
  let outages = 0;
  await page.routeWebSocket('wss://wisp.invalid/offline', socket => {
    outages++;
    socket.close({ code:1011, reason:'unavailable' });
  });
  const server = createServer(async (request, response) => {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    upstream.push([request.method, request.url, [...Buffer.concat(chunks)]]);
    response.setHeader('Set-Cookie', 'test=ignored');
    if (request.url === '/limit') {
      response.end(Buffer.alloc(4194305));
      return;
    }
    if (request.url === '/stream') {
      response.write('partial');
      return;
    }
    if (request.url === '/redirect') response.writeHead(302, { Location: '/never' });
    response.end(Buffer.from([254, 0, 128]));
  });
  server.listen(0, '127.0.0.1');
  try {
    await once(server, 'listening');
    const port = server.address().port;
    const { connections, wispBaseUrl } = await routeWispPeer(page, port);
    await page.route('https://probe.invalid/**', async route => {
      const request = route.request();
      const path = new URL(request.url()).pathname;
      const headers = { 'Access-Control-Allow-Origin': '*', 'Access-Control-Allow-Methods':'POST, GET' };
      if (request.method() === 'OPTIONS') return route.fulfill({ headers });
      direct.push([request.method(), path, [...(request.postDataBuffer() ?? [])]]);
      if (path === '/limit') return route.fulfill({ headers, body:Buffer.alloc(4194305) });
      if (path === '/redirect') return route.fulfill({ status:302, headers:{ ...headers, Location:'/never' } });
      if (path === '/opaque') return route.abort('failed');
      await route.fulfill({ headers, body: path === '/post' ? Buffer.from([255, 0, 129]) : 'ok' });
    });
    await setup(page, origin);
    const result = await page.evaluate(async ({ base, port }) => {
      const api = await import('/transport.mjs');
      const host = await openHost('transport');
      const descriptor = await host.descriptor();
      const url = 'https://probe.invalid/post';
      const body = new Uint8Array([0, 128, 255]);
      const post = { method: 'POST', url, body };
      const fail = async promise => {
        try { await promise; } catch (error) { return error.wispStage ?? error.code ?? 'failure'; }
        throw Error('Unexpected network success');
      };
      const direct = await host.network.fetch(post);
      const output = await shell('transport', 'curl https://probe.invalid/shell');
      const wget = await shell('transport', 'wget -qO- https://probe.invalid/wget');
      const blocked = () => Promise.all([
        fail(host.network.fetch({ url: location.href })),
        fail(host.network.fetch({ url, headers: [['Cookie', 'blocked']] })),
        fail(host.network.fetch({ ...post, body: new Uint8Array(1048577) })),
        fail(host.network.fetch({ url: 'http://127.0.0.1:' + port })),
      ]);
      const before = await blocked();
      const get = path => host.network.fetch({ url:'https://probe.invalid/' + path }, AbortSignal.timeout(15000));
      const directLimit = await fail(get('limit'));
      await fail(get('redirect'));
      const opaque = await fail(get('opaque'));
      api.saveWispConfig('wss://wisp.invalid/offline', '2');
      const outage = await fail(host.network.fetch(post, AbortSignal.timeout(10000)));
      api.saveWispConfig(base + 'v1-open', '1');
      const pending = host.network.fetch(post);
      api.saveWispConfig(base + 'v2-open', '2');
      const failedRequest = await fail(pending);
      await fail(shell('transport', 'curl https://probe.invalid/through-wisp'));
      api.saveWispConfig(base + 'v2-auth', '2', { username:'alice', password:'wrong' });
      const failedAuth = await fail(host.network.fetch(post));
      api.saveWispConfig(base + 'v2-auth', '2', { username:'alice', password:'s3cr3t' });
      const after = await blocked();
      await fail(host.network.fetch(post));
      // Positive binary round trip below the HTTPS-only Host boundary. The
      // fixture peer forwards only to the ephemeral loopback HTTP listener.
      const proxy = path => api.executeHttpFetch(new URL('http://127.0.0.1:' + port + path),
        { method:'POST', headers:new Headers(), body, signal:AbortSignal.timeout(10000) });
      const response = await proxy('/binary');
      const bytes = [...new Uint8Array(await response.arrayBuffer())];
      await fail(proxy('/redirect'));
      const stream = await proxy('/stream');
      const reader = stream.body.getReader();
      const first = await reader.read();
      if (first.done || !first.value.length) throw Error('Missing Wisp stream bytes');
      await reader.cancel();
      reader.releaseLock();
      // Use the actual Wisp stream at the Host's response reader. Only the
      // fixture maps the synthetic origin to the loopback HTTP target.
      const transport = host.network.transport;
      host.network.transport = (url, init) => transport(new URL('http://127.0.0.1:' + port + url.pathname), init);
      const proxyLimit = await fail(get('limit'));
      host.network.transport = transport;
      api.clearWispConfig();
      const restored = await shell('transport', 'curl https://probe.invalid/restored');
      const stable = descriptor.descriptor_digest === (await host.descriptor()).descriptor_digest;
      await host.close();
      return { proxyLimit, directLimit, opaque, outage, wget, failedAuth, failedRequest, direct:[...direct.body], output, before, after, bytes, restored, stable,
        cookie:response.headers.has('set-cookie'), description:descriptor.info.description };
    }, { base: wispBaseUrl, port });
    assert.equal(result.directLimit, 'limit');
    assert.equal(result.proxyLimit, 'limit');
    assert.equal(result.opaque, 'failure');
    assert.equal(outages, 1);
    assert.ok(['upgrade','negotiation'].includes(result.outage), String(result.outage));
    assert.equal(result.failedRequest, 'request');
    assert.equal(result.failedAuth, 'authentication');
    assert.equal(result.stable, true);
    assert.doesNotMatch(result.description, /empty destination allowlist|s3cr3t/);
    assert.deepEqual(result.direct, [255,0,129]);
    assert.equal(result.output.trim(), 'ok');
    assert.equal(result.wget.trim(), 'ok');
    assert.equal(result.restored.trim(), 'ok');
    assert.deepEqual(result.before, ['denied','denied','limit','denied']);
    assert.deepEqual(result.after, result.before);
    assert.deepEqual(result.bytes, [254,0,128]);
    assert.equal(result.cookie, false);
    assert.deepEqual(direct, [['POST','/post',[0,128,255]],['GET','/shell',[]],['GET','/wget',[]],
      ['GET','/limit',[]],['GET','/redirect',[]],['GET','/opaque',[]],['GET','/restored',[]]]);
    assert.deepEqual(upstream, [['POST','/binary',[0,128,255]],['POST','/redirect',[0,128,255]],['POST','/stream',[0,128,255]],['GET','/limit',[]]]);
    assert.deepEqual(connections.map(c => [c.mode,c.rejected,c.connects.map(x => x.host)]), [
      ['v1-open',false,['probe.invalid']], ['v2-open',false,['probe.invalid']],
      ['v2-auth',true,[]], ['v2-auth',false,['probe.invalid']],
      ['v2-auth',false,['127.0.0.1']], ['v2-auth',false,['127.0.0.1']],
      ['v2-auth',false,['127.0.0.1']], ['v2-auth',false,['127.0.0.1']],
    ]);
  } finally {
    await page.close();
    server.closeAllConnections();
    server.close();
  }
}
