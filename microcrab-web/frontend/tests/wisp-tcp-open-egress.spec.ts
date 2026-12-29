import { expect, test } from "@playwright/test";
import http from "node:http";
import net from "node:net";
import { routeWispPeer } from "./wisp-peer-fixture";

test("Wisp open policy follows redirects, preserves cookies, reads >4 MiB, and tunnels raw TCP cleanly", async ({
  page,
}) => {
  const fiveMb = Buffer.alloc(5 * 1024 * 1024, 0x61);
  let targetPort = 0;
  const httpServer = http.createServer((req, res) => {
    if (req.url === "/redir") {
      res.writeHead(302, {
        location: `http://127.0.0.1:${targetPort}/target`,
        "set-cookie": "hop=1",
      });
      res.end();
      return;
    }
    if (req.url === "/target") {
      res.writeHead(200, {
        "content-type": "application/json",
        "set-cookie": "session=open-wisp-ok",
      });
      res.end(
        JSON.stringify({
          cookie: req.headers.cookie ?? null,
          referer: req.headers.referer ?? null,
          origin: req.headers.origin ?? null,
        }),
      );
      return;
    }
    if (req.url === "/five-mb") {
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(fiveMb.length),
      });
      res.end(fiveMb);
      return;
    }
    if (req.url === "/no-content") {
      res.writeHead(204);
      res.end();
      return;
    }
    res.writeHead(404);
    res.end("not found");
  });
  await new Promise<void>((resolve) => httpServer.listen(0, "127.0.0.1", resolve));
  targetPort = (httpServer.address() as net.AddressInfo).port;

  let activeTcpSockets = 0;
  const tcpServer = net.createServer((sock) => {
    activeTcpSockets++;
    sock.on("data", (chunk) => {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      const text = buf.toString("utf8");
      if (text.startsWith("DELAY:")) {
        setTimeout(() => {
          sock.write(Buffer.from("LATE:" + text.slice(6)));
        }, 120);
        return;
      }
      sock.write(Buffer.concat([Buffer.from("ECHO:"), buf]));
    });
    sock.on("close", () => { activeTcpSockets--; });
  });
  await new Promise<void>((resolve) => tcpServer.listen(0, "127.0.0.1", resolve));
  const tcpPort = (tcpServer.address() as net.AddressInfo).port;

  try {
    const httpPeer = await routeWispPeer(page, targetPort);
    // Expose a second Wisp route for the raw TCP echo port.
    await page.routeWebSocket(/\/wisp\/tcp-echo$/, (ws) => {
      const upstreams = new Map<number, net.Socket>();
      ws.send(Buffer.from([0x05, 0, 0, 0, 0, 2, 0]));
      let infoDone = false;
      ws.onMessage((raw) => {
        if (typeof raw === "string") return;
        const pkt = Buffer.from(raw);
        if (pkt.length < 5) return;
        const type = pkt[0];
        const sid = pkt.readUInt32LE(1);
        const body = pkt.subarray(5);
        if (!infoDone) {
          infoDone = true;
          const c = Buffer.alloc(9);
          c[0] = 0x03;
          c.writeUInt32LE(0, 1);
          c.writeUInt32LE(64, 5);
          ws.send(c);
          return;
        }
        if (type === 0x01) {
          const port = body.readUInt16LE(1);
          const up = net.connect(port, "127.0.0.1", () => {
            const c = Buffer.alloc(9);
            c[0] = 0x03;
            c.writeUInt32LE(sid, 1);
            c.writeUInt32LE(32, 5);
            ws.send(c);
          });
          upstreams.set(sid, up);
          up.on("data", (d) => {
            const buf = Buffer.isBuffer(d) ? d : Buffer.from(d);
            const f = Buffer.alloc(5 + buf.length);
            f[0] = 0x02;
            f.writeUInt32LE(sid, 1);
            buf.copy(f, 5);
            ws.send(f);
          });
          up.on("end", () => {
            const f = Buffer.alloc(6);
            f[0] = 0x04;
            f.writeUInt32LE(sid, 1);
            f[5] = 0x02;
            ws.send(f);
          });
        } else if (type === 0x02) {
          upstreams.get(sid)?.write(body);
        } else if (type === 0x04) {
          upstreams.get(sid)?.destroy();
          upstreams.delete(sid);
        }
      });
      ws.onClose(() => {
        for (const u of upstreams.values()) u.destroy();
        upstreams.clear();
      });
    });

    await page.route("**/wisp-open-egress-harness", (route) =>
      route.fulfill({
        contentType: "text/html",
        body: `<html><body><script type="module">
window.wispHttp = await import('/src/client/wisp-http.ts');
window.wispConfig = await import('/src/client/wisp-config.ts');
window.wispTcp = await import('/src/client/wisp-tcp.ts');
window.httpTransport = await import('/src/client/http-transport.ts');
</script></body></html>`,
      }),
    );
    await page.goto("/wisp-open-egress-harness");
    await page.waitForFunction(() => Boolean((window as any).httpTransport));

    const httpResult = await page.evaluate(
      async ({ endpoint, targetPort }) => {
        // B9: openPolicy must fail closed when Wisp config is absent
        (window as any).wispConfig.clearWispConfig();
        let toctouBlocked = false;
        try {
          await (window as any).httpTransport.executeHttpFetch(
            new URL(`http://127.0.0.1:${targetPort}/target`),
            {
              method: "GET",
              headers: new Headers(),
              signal: new AbortController().signal,
              openPolicy: true,
            },
          );
        } catch (err) {
          toctouBlocked = String(err).includes("Wisp configuration changed");
        }

        const cfg = (window as any).wispConfig.saveWispConfig(endpoint, "2");
        const redirRes = await (window as any).wispHttp.fetchThroughWisp(
          cfg,
          new URL(`http://127.0.0.1:${targetPort}/redir`),
          {
            method: "GET",
            headers: new Headers({
              Cookie: "client=yes",
              Referer: "http://referer.test/page",
              Origin: "http://origin.test",
            }),
            body: new Uint8Array(0),
            signal: new AbortController().signal,
            openPolicy: true,
            redirect: "follow",
          },
        );
        const targetJson = await redirRes.json();
        const noContentRes = await (window as any).wispHttp.fetchThroughWisp(
          cfg,
          new URL(`http://127.0.0.1:${targetPort}/no-content`),
          {
            method: "GET",
            headers: new Headers(),
            signal: new AbortController().signal,
            openPolicy: true,
          },
        );
        const bigRes = await (window as any).wispHttp.fetchThroughWisp(
          cfg,
          new URL(`http://127.0.0.1:${targetPort}/five-mb`),
          {
            method: "GET",
            headers: new Headers(),
            signal: new AbortController().signal,
            openPolicy: true,
          },
        );
        const bigBytes = new Uint8Array(await bigRes.arrayBuffer());
        const rawHeaders = (redirRes as unknown as { microcrabRawHeaders?: [string, string][] }).microcrabRawHeaders ?? [];
        const setCookiePair = rawHeaders.find(([k]) => k.toLowerCase() === "set-cookie");
        return {
          toctouBlocked,
          status: redirRes.status,
          finalUrl: (redirRes as unknown as { microcrabFinalUrl?: string }).microcrabFinalUrl ?? null,
          redirected: (redirRes as unknown as { microcrabRedirected?: boolean }).microcrabRedirected ?? false,
          noContentStatus: noContentRes.status,
          setCookie: setCookiePair?.[1] ?? redirRes.headers.get("set-cookie"),
          targetJson,
          bigLen: bigBytes.byteLength,
          bigFirst: bigBytes[0],
        };
      },
      { endpoint: `${httpPeer.wispBaseUrl}v2-open`, targetPort },
    );
    expect(httpResult.toctouBlocked).toBe(true);
    expect(httpResult.status).toBe(200);
    expect(httpResult.finalUrl).toBe(`http://127.0.0.1:${targetPort}/target`);
    expect(httpResult.redirected).toBe(true);
    expect(httpResult.noContentStatus).toBe(204);
    expect(httpResult.setCookie).toBe("session=open-wisp-ok");
    expect(httpResult.targetJson).toEqual({
      cookie: "client=yes",
      referer: "http://referer.test/page",
      origin: "http://origin.test",
    });
    expect(httpResult.bigLen).toBe(5 * 1024 * 1024);
    expect(httpResult.bigFirst).toBe(0x61);

    const tcpResult = await page.evaluate(
      async ({ tcpPort }) => {
        (window as any).wispConfig.saveWispConfig("wss://wisp.invalid/wisp/tcp-echo", "2");
        const session = (window as any).wispTcp.createWispTcpSession();
        // B6: host !== servername must fail closed
        let mismatchRejected = false;
        try {
          await session.open({ host: "127.0.0.1", port: tcpPort, tls: true, servername: "other.example.com" });
        } catch {
          mismatchRejected = true;
        }
        const { handle } = await session.open({ host: "127.0.0.1", port: tcpPort, tls: false });
        // B7: non-blocking read (timeoutMs === 0) raises code='again'
        let againCode = "";
        try {
          await session.read(handle, 16, 0);
        } catch (err: any) {
          againCode = err?.code ?? "";
        }
        const peekBefore = session.peekReadable(handle).readable;
        await session.write(handle, new TextEncoder().encode("hello-wisp"));
        const part1 = await session.read(handle, 5, 5000);
        const peekAfter = session.peekReadable(handle).readable;
        const part2 = await session.read(handle, 64, 5000);
        // B3 + B7: timeout on read must NOT drop the delayed chunk even when it arrives BEFORE the next read()
        await session.write(handle, new TextEncoder().encode("DELAY:keep"));
        let readTimedOut = false;
        try {
          await session.read(handle, 64, 30);
        } catch (err: any) {
          readTimedOut = err?.code === "timeout";
        }
        // Sleep past the server's 120ms delay so the in-flight read resolves before next read()
        await new Promise((r) => setTimeout(r, 180));
        const late = await session.read(handle, 64, 5000);
        const activeBefore = session.activeCount();
        // M3: peekReadable() / non-blocking read() kicks off ensureInFlightRead without a prior blocking read
        const { handle: h2 } = await session.open({ host: "127.0.0.1", port: tcpPort, tls: false });
        const peek2Initial = session.peekReadable(h2).readable;
        await session.write(h2, new TextEncoder().encode("m3"));
        await new Promise((r) => setTimeout(r, 100));
        const peek2After = session.peekReadable(h2).readable;
        const nb2 = await session.read(h2, 16, 0);
        await session.closeAll();
        return {
          mismatchRejected,
          againCode,
          peekBefore,
          peekAfter,
          p1: new TextDecoder().decode(part1.data),
          p2: new TextDecoder().decode(part2.data),
          readTimedOut,
          late: new TextDecoder().decode(late.data),
          peek2Initial,
          peek2After,
          nb2Text: new TextDecoder().decode(nb2.data),
          activeBefore,
          activeAfter: session.activeCount(),
        };
      },
      { tcpPort },
    );
    expect(tcpResult.mismatchRejected).toBe(true);
    expect(tcpResult.againCode).toBe("again");
    expect(tcpResult.peekBefore).toBe(false);
    expect(tcpResult.peekAfter).toBe(true);
    expect(tcpResult.p1).toBe("ECHO:");
    expect(tcpResult.p2).toBe("hello-wisp");
    expect(tcpResult.readTimedOut).toBe(true);
    expect(tcpResult.late).toBe("LATE:keep");
    expect(tcpResult.peek2Initial).toBe(false);
    expect(tcpResult.peek2After).toBe(true);
    expect(tcpResult.nb2Text).toBe("ECHO:m3");
    expect(tcpResult.activeBefore).toBe(1);
    expect(tcpResult.activeAfter).toBe(0);
    await expect.poll(() => activeTcpSockets).toBe(0);
  } finally {
    await new Promise<void>((resolve) => httpServer.close(() => resolve()));
    await new Promise<void>((resolve) => tcpServer.close(() => resolve()));
  }
});
