// Opt-in, read-only certificate check. TLS terminates at Epoxy in the
// browser and example.com. The local relay never sees HTTP plaintext.
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { request } from 'node:http';
import { connect, createServer } from 'node:net';
import { routeWispPeer } from '../tests/wisp-peer-fixture.ts';
import { setup } from './shared-workspace-fixture.mjs';

function relay(client) {
  const pipe = upstream => {
    upstream.on('error', () => client.destroy());
    client.once('close', () => upstream.destroy());
    upstream.pipe(client).pipe(upstream);
  };
  client.on('error', () => client.destroy());
  client.setTimeout(15000, () => client.destroy());
  if (!process.env.HTTPS_PROXY) {
    pipe(connect(443, 'example.com'));
    return;
  }
  const proxy = new URL(process.env.HTTPS_PROXY);
  if (proxy.protocol !== 'http:' || proxy.username || proxy.password) {
    client.destroy();
    return;
  }
  const tunnel = request({ hostname: proxy.hostname, port: proxy.port || 80,
    method:'CONNECT', path:'example.com:443', headers:{ Host:'example.com:443' } });
  tunnel.on('error', () => client.destroy());
  tunnel.on('connect', (response, socket) => {
    if (response.statusCode === 200 && !client.destroyed) pipe(socket);
    else { socket.destroy(); client.destroy(); }
  });
  tunnel.setTimeout(12000, () => tunnel.destroy());
  tunnel.end();
}

export async function verifyHttps(context, origin) {
  const page = await context.newPage();
  const server = createServer(relay);
  server.listen(0, '127.0.0.1');
  try {
    await once(server, 'listening');
    const { connections, wispBaseUrl } = await routeWispPeer(page, 0, server.address().port);
    await setup(page, origin);
    for (const version of ['1','2']) {
      const result = await page.evaluate(async ({ version, base }) => {
        const api = await import('/transport.mjs');
        const host = await openHost('tls-' + version);
        try {
          api.saveWispConfig(base + 'v' + version + '-open', version);
          const response = await host.network.fetch({ url:'https://example.com/' }, AbortSignal.timeout(20000));
          return [response.status, new TextDecoder().decode(response.body).includes('Example Domain')];
        } finally {
          api.clearWispConfig();
          await host.close();
        }
      }, { version, base:wispBaseUrl });
      assert.deepEqual(result, [200,true]);
    }
    assert.deepEqual(connections.map(c => [c.mode, c.connects.map(x => [x.host,x.port])]),
      [['v1-open',[['example.com',443]]], ['v2-open',[['example.com',443]]]]);
    console.log('Wisp v1/v2 certificate-validated HTTPS GET passed');
  } finally {
    await page.close();
    server.close();
  }
}
