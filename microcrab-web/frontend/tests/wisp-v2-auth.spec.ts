import { expect, test, type Page } from "@playwright/test";
import http from "node:http";
import net from "node:net";

import { routeWispPeer } from "./wisp-peer-fixture";

async function startHarness(page: Page) {
  let targetHits = 0;
  const targetServer = http.createServer((req, res) => {
    targetHits++;
    res.writeHead(200, {
      "content-type": "application/json",
      "access-control-allow-origin": "*",
    });
    res.end(
      JSON.stringify({
        ok: true,
        method: req.method,
        url: req.url,
        hits: targetHits,
      }),
    );
  });
  await new Promise<void>((resolve) =>
    targetServer.listen(0, "127.0.0.1", resolve),
  );
  const targetAddr = targetServer.address() as net.AddressInfo;

  const peer = await routeWispPeer(page, targetAddr.port);
  return {
    targetUrl: `http://127.0.0.1:${targetAddr.port}/plugin-check`,
    ...peer,
    targetHits: () => targetHits,
    close: async () => {
      await new Promise<void>((resolve) => targetServer.close(() => resolve()));
    },
  };
}

test("Wisp v2 0x02 password authentication enforces spec wire format, rejects invalid/missing creds cleanly, and preserves v1/v2", async ({
  page,
}) => {
  const harness = await startHarness(page);
  try {
    await page.route("**/wisp-v2-auth-harness", (route) =>
      route.fulfill({
        contentType: "text/html",
        body: `<html><body><script type="module">
const wispHttp = await import('/src/client/wisp-http.ts');
const wispConfig = await import('/src/client/wisp-config.ts');
const pluginNetwork = await import('/src/client/plugin-network.ts');
window.wispTest = { ...wispHttp, ...wispConfig, ...pluginNetwork };
</script></body></html>`,
      }),
    );
    await page.goto("/wisp-v2-auth-harness");
    await page.waitForFunction(() => Boolean((window as any).wispTest));

    // 1. Unit wire encoding checks against easy-wisp / epoxy-server 0x02 spec
    const tlv = await page.evaluate(() => {
      const api = (window as any).wispTest;
      const bytes = api.encodePasswordAuthExtension("alice", "s3cr3t");
      let rejectedOver255 = false;
      try {
        api.encodePasswordAuthExtension("ä".repeat(128), "pw");
      } catch {
        rejectedOver255 = true;
      }
      return { bytes: Array.from(bytes), rejectedOver255 };
    });
    expect(tlv.rejectedOver255).toBe(true);
    expect(tlv.bytes).toEqual([
      0x02, 12, 0, 0, 0,
      5,
      ...Buffer.from("alice", "utf8"),
      ...Buffer.from("s3cr3t", "utf8"),
    ]);

    // 2. Valid credentials through Wisp v2 0x02 auth
    const validRes = await page.evaluate(
      async ({ endpoint, targetUrl }) => {
        const api = (window as any).wispTest;
        api.saveWispConfig(endpoint, "2", {
          username: "alice",
          password: "s3cr3t",
        });
        const response = await api.executePluginHttpFetch(new URL(targetUrl), {
          method: "GET",
          headers: new Headers(),
          signal: new AbortController().signal,
        });
        return { status: response.status, body: await response.json() };
      },
      {
        endpoint: `${harness.wispBaseUrl}v2-auth`,
        targetUrl: harness.targetUrl,
      },
    );
    expect(validRes.status).toBe(200);
    expect(validRes.body).toEqual({
      ok: true,
      method: "GET",
      url: "/plugin-check",
      hits: 1,
    });
    expect(harness.connections[0].authAttempt).toEqual({
      username: "alice",
      password: "s3cr3t",
    });
    expect(harness.connections[0].connects).toHaveLength(1);

    // 3. Wrong credentials: rejected before CONNECT, no direct Fetch replay, no v1 downgrade
    const hitsBeforeWrong = harness.targetHits();
    const wrongRejected = await page.evaluate(
      async ({ endpoint, targetUrl }) => {
        const api = (window as any).wispTest;
        api.saveWispConfig(endpoint, "2", {
          username: "alice",
          password: "wrong",
        });
        try {
          await api.executePluginHttpFetch(new URL(targetUrl), {
            method: "GET",
            headers: new Headers(),
            signal: new AbortController().signal,
          });
          return { rejected: false };
        } catch (err) {
          return { rejected: true, message: String(err) };
        }
      },
      {
        endpoint: `${harness.wispBaseUrl}v2-auth`,
        targetUrl: harness.targetUrl,
      },
    );
    expect(wrongRejected.rejected).toBe(true);
    expect(wrongRejected.message).not.toContain("wrong");
    expect(harness.targetHits()).toBe(hitsBeforeWrong);
    expect(harness.connections.slice(1).every((c) => c.rejected && c.connects.length === 0)).toBe(true);

    // 4. Missing credentials against auth-requiring v2 peer: rejected without stream/fetch/v1 downgrade
    const connCountBeforeMissing = harness.connections.length;
    const missingRejected = await page.evaluate(
      async ({ endpoint, targetUrl }) => {
        const api = (window as any).wispTest;
        api.saveWispConfig(endpoint, "2");
        try {
          await api.executePluginHttpFetch(new URL(targetUrl), {
            method: "GET",
            headers: new Headers(),
            signal: new AbortController().signal,
          });
          return { rejected: false };
        } catch {
          return { rejected: true };
        }
      },
      {
        endpoint: `${harness.wispBaseUrl}v2-auth`,
        targetUrl: harness.targetUrl,
      },
    );
    expect(missingRejected.rejected).toBe(true);
    expect(harness.targetHits()).toBe(hitsBeforeWrong);
    const missingConns = harness.connections.slice(connCountBeforeMissing);
    expect(missingConns.length).toBeGreaterThanOrEqual(1);
    expect(missingConns.every((c) => c.rejected && c.connects.length === 0)).toBe(true);

    // 5. Unauthenticated v2 peer still works without credentials
    const openV2 = await page.evaluate(
      async ({ endpoint, targetUrl }) => {
        const api = (window as any).wispTest;
        api.saveWispConfig(endpoint, "2");
        const r = await api.executePluginHttpFetch(new URL(targetUrl), {
          method: "GET",
          headers: new Headers(),
          signal: new AbortController().signal,
        });
        return r.status;
      },
      {
        endpoint: `${harness.wispBaseUrl}v2-open`,
        targetUrl: harness.targetUrl,
      },
    );
    expect(openV2).toBe(200);

    // 6. Unauthenticated v1 peer still works
    const openV1 = await page.evaluate(
      async ({ endpoint, targetUrl }) => {
        const api = (window as any).wispTest;
        api.saveWispConfig(endpoint, "1");
        const r = await api.executePluginHttpFetch(new URL(targetUrl), {
          method: "GET",
          headers: new Headers(),
          signal: new AbortController().signal,
        });
        return r.status;
      },
      {
        endpoint: `${harness.wispBaseUrl}v1-open`,
        targetUrl: harness.targetUrl,
      },
    );
    expect(openV1).toBe(200);
  } finally {
    await harness.close();
  }
});
