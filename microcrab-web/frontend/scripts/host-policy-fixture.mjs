// Bounded offline test adapter for actual Server HostFrame requests. Each
// line on stdin represents one request or a test control. No application port.
import { chromium, firefox } from '@playwright/test';
import { createInterface } from 'node:readline';
import { fixtureContext } from './split-fixture-assets.mjs';
import { routeWispPeer } from '../tests/wisp-peer-fixture.ts';

const browser = process.argv[3] === 'firefox'
  ? await firefox.launch({ executablePath: process.env.FIREFOX_EXECUTABLE })
  : await chromium.launch({ channel:'chrome' });
try {
  const { context, origin } = await fixtureContext(browser);
  const page = await context.newPage();
  const { connections, wispBaseUrl } = await routeWispPeer(page, 0);
  let direct = 0, launches = 0;
  await page.route('https://probe.invalid/**', async route => {
    direct++;
    await route.fulfill({ body:'admitted', headers:{ 'Access-Control-Allow-Origin':'*' } });
  });
  await page.goto(origin);
  for await (const line of createInterface({ input:process.stdin })) {
    const message = JSON.parse(line);
    if (['shell_launch', 'process_spawn'].includes(message.frame?.method?.method)) launches++;
    const result = await page.evaluate(async ({ message, base }) => {
      const api = await import('/transport.mjs');
      if (message.open) {
        const { openBrowserHost } = await import('/start.mjs');
        window.events = [];
        window.host = await openBrowserHost({
          ...message.open, backend:location.origin, manifestUrl:'/current.json',
          transport:api.executeHttpFetch, onFrame:frame => events.push(frame),
        });
        return { descriptor:await host.descriptor(), lease:host.lease };
      }
      if (message.select) {
        if (message.select === 'direct') api.clearWispConfig();
        else api.saveWispConfig(base + 'v' + message.select + '-open', message.select);
      } else if (message.frame) {
        if (message.frame.kind !== 'detach') await host.handle(message.frame, host.workspace.scope, frame => events.push(frame));
      } else if (message.close) {
        await host.close();
      }
      return { frames:events.splice(0) };
    }, { message, base:wispBaseUrl });
    const modes = connections.map(c => c.mode);
    const counts = [launches, direct, ...['v1-open','v2-open'].map(mode => modes.filter(m => m === mode).length)];
    process.stdout.write(JSON.stringify({ ...result, counts }) + '\n');
  }
} finally {
  await browser.close();
}
