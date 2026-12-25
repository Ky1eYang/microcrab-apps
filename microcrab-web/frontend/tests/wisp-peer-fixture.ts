import type { Page } from "@playwright/test";
import net from "node:net";

type PeerMode = "v2-auth" | "v2-open" | "v1-open";

interface RecordedWispConnection {
  mode: PeerMode;
  authAttempt?: { username: string; password: string };
  connects: { host: string; port: number; streamType: number }[];
  rejected: boolean;
}

function makeWispContinue(streamId = 0, credits = 32): Buffer {
  const pkt = Buffer.alloc(9);
  pkt[0] = 0x03;
  pkt.writeUInt32LE(streamId, 1);
  pkt.writeUInt32LE(credits, 5);
  return pkt;
}

function makeWispData(streamId: number, data: Buffer): Buffer {
  const pkt = Buffer.alloc(5 + data.length);
  pkt[0] = 0x02;
  pkt.writeUInt32LE(streamId, 1);
  data.copy(pkt, 5);
  return pkt;
}

function makeWispClose(streamId: number, reason = 0x02): Buffer {
  const pkt = Buffer.alloc(6);
  pkt[0] = 0x04;
  pkt.writeUInt32LE(streamId, 1);
  pkt[5] = reason;
  return pkt;
}

function parseWispExtensions(payload: Buffer): Map<number, Buffer> {
  const exts = new Map<number, Buffer>();
  let offset = 0;
  while (offset + 5 <= payload.length) {
    const id = payload[offset];
    const len = payload.readUInt32LE(offset + 1);
    offset += 5;
    if (offset + len > payload.length) break;
    exts.set(id, payload.subarray(offset, offset + len));
    offset += len;
  }
  return exts;
}

export async function routeWispPeer(page: Page, targetPort: number, exampleTunnel?: number) {
  const connections: RecordedWispConnection[] = [];
  await page.routeWebSocket(/\/wisp\/(v2-auth|v2-open|v1-open)$/, (ws) => {
    const reqUrl = new URL(ws.url());
    const mode = (reqUrl.pathname.split("/").pop() ?? "v2-auth") as PeerMode;
    const record: RecordedWispConnection = {
      mode,
      connects: [],
      rejected: false,
    };
    connections.push(record);

    const upstreamSockets = new Map<number, net.Socket>();
    let infoDone = mode === "v1-open";

    if (mode === "v1-open") {
      ws.send(makeWispContinue(0, 64));
    } else {
      // Server INFO (0x05): stream=0, major=2, minor=0, UDP ext (0x01)
      ws.send(Buffer.from([0x05, 0, 0, 0, 0, 2, 0, 0x01, 0, 0, 0, 0]));
    }

    ws.onMessage((raw) => {
      if (typeof raw === "string") return;
      const pkt = Buffer.from(raw);
      if (pkt.length < 5) return;
      const type = pkt[0];
      const streamId = pkt.readUInt32LE(1);
      const body = pkt.subarray(5);

      if (!infoDone) {
        if (type !== 0x05 || body.length < 2) {
          record.rejected = true;
          ws.send(makeWispClose(0, 0x03));
          ws.close({ code: 1008, reason: "Invalid INFO" });
          return;
        }
        const exts = parseWispExtensions(body.subarray(2));
        const authPayload = exts.get(0x02);
        if (authPayload && authPayload.length >= 1) {
          const userLen = authPayload[0];
          if (1 + userLen <= authPayload.length) {
            const username = authPayload
              .subarray(1, 1 + userLen)
              .toString("utf8");
            const password = authPayload.subarray(1 + userLen).toString("utf8");
            record.authAttempt = { username, password };
          }
        }
        if (mode === "v2-auth") {
          const ok =
            record.authAttempt?.username === "alice" &&
            record.authAttempt?.password === "s3cr3t";
          if (!ok) {
            record.rejected = true;
            ws.send(makeWispClose(0, 0x03));
            ws.close({ code: 1008, reason: "Authentication rejected" });
            return;
          }
        }
        infoDone = true;
        ws.send(makeWispContinue(0, 64));
        return;
      }

      if (type === 0x01 && body.length >= 3) {
        const streamType = body[0];
        const port = body.readUInt16LE(1);
        const host = body.subarray(3).toString("utf8");
        record.connects.push({ host, port, streamType });
        // The optional TLS probe can reach only the fixture's loopback
        // tunnel. Never accept a dial address from a guest.
        const localPort = host === "example.com" && port === 443
          ? exampleTunnel
          : host === "127.0.0.1" && port === targetPort ? targetPort : undefined;
        if (!localPort || streamType !== 1) {
          ws.send(makeWispClose(streamId, 0x03));
          return;
        }
        const upstream = net.connect(localPort, "127.0.0.1", () => {
          ws.send(makeWispContinue(streamId, 32));
        });
        upstreamSockets.set(streamId, upstream);
        upstream.on("data", (data) => {
          const bytes = typeof data === "string" ? Buffer.from(data) : data;
          ws.send(makeWispData(streamId, bytes));
        });
        upstream.on("end", () => {
          ws.send(makeWispClose(streamId, 0x02));
        });
        upstream.on("error", () => {
          ws.send(makeWispClose(streamId, 0x03));
        });
      } else if (type === 0x02) {
        upstreamSockets.get(streamId)?.write(body);
      } else if (type === 0x04) {
        upstreamSockets.get(streamId)?.end();
        upstreamSockets.delete(streamId);
      }
    });

    ws.onClose(() => {
      for (const upstream of upstreamSockets.values()) upstream.destroy();
      upstreamSockets.clear();
    });
  });

  return {
    connections,
    wispBaseUrl: "wss://wisp.invalid/wisp/",
  };
}
