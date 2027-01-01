import test, { beforeEach } from "node:test";
import assert from "node:assert/strict";

const calls = [];
const assets = [];
const desktopWindow = {
  __TAURI_INTERNALS__: {
    invoke: async (command, args) => {
      calls.push({ command, args });
      if (command === "transport_http") {
        return { status: 200, headers: [], bodyBase64: btoa("ok") };
      }
      return 1;
    },
    transformCallback: () => 1,
  },
  fetch: async (input) => {
    assets.push(String(input));
    return new Response("asset");
  },
};
Object.assign(globalThis, {
  window: desktopWindow,
  location: new URL("tauri://localhost/index.html"),
});

import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const bundled = await build({
  stdin: {
    contents:
      'export * as transport from "./client/transport"; export * as workspace from "./features/desktop/workspace";',
    resolveDir: fileURLToPath(new URL("../src", import.meta.url)),
    loader: "ts",
  },
  bundle: true,
  write: false,
  format: "esm",
  platform: "browser",
  logLevel: "silent",
});
const { transport, workspace } = await import(
  "data:text/javascript;base64," +
    Buffer.from(bundled.outputFiles[0].contents).toString("base64")
);

function snapshot(overrides = {}) {
  return {
    workMode: "local_daemon",
    daemonStatus: "running",
    activeServerId: null,
    servers: [],
    authStates: {},
    keychainStatus: { status: "available" },
    memoryOnlyConsented: false,
    ...overrides,
  };
}

beforeEach(() => {
  calls.length = 0;
  assets.length = 0;
  Object.assign(globalThis, {
    window: desktopWindow,
    location: new URL("tauri://localhost/"),
  });
  transport.resetClientTransport();
  transport.setDesktopTransportBinding(null);
});

test("workspace waits for the local daemon and requires sign-in for servers", () => {
  assert.equal(
    workspace.desktopWorkspaceBinding(snapshot({ daemonStatus: "starting" })),
    null,
  );
  assert.equal(
    workspace.desktopWorkspaceBinding(snapshot({ daemonStatus: "failed" })),
    null,
  );
  assert.deepEqual(workspace.desktopWorkspaceBinding(snapshot()), {
    mode: "local_daemon",
    base: transport.DESKTOP_LOCAL_API_BASE,
    serverId: null,
  });
  const remote = snapshot({
    workMode: "remote_server",
    activeServerId: "server-1",
    servers: [
      { id: "server-1", label: "Server", origin: "https://server.example" },
    ],
  });
  assert.equal(workspace.desktopWorkspaceBinding(remote), null);
  remote.authStates = {
    "server-1": {
      kind: "signed_in",
      display_name: "User",
      owner: "user",
      expires_at: 1,
    },
  };
  assert.deepEqual(workspace.desktopWorkspaceBinding(remote), {
    mode: "remote_server",
    base: "https://server.example/",
    serverId: "server-1",
  });
  remote.authStates["server-1"] = { kind: "expired" };
  assert.equal(workspace.desktopWorkspaceBinding(remote), null);
});

test("local conversation HTTP and WebSocket traffic uses the daemon transport", async () => {
  workspace.bindDesktopSnapshot(snapshot());
  const first = transport.getDesktopTransportBinding();
  workspace.bindDesktopSnapshot(snapshot());
  assert.equal(transport.getDesktopTransportBinding(), first);

  const client = transport.getClientTransport();
  const response = await client.fetch("/api/sessions?limit=2", {
    method: "POST",
    body: "{}",
    serverId: "old-server",
  });
  assert.equal(await response.text(), "ok");
  await client.fetch("http://127.0.0.1:4096/api/auth/session");
  client.openWebSocket("tauri://localhost/api/ws");
  assert.deepEqual(
    calls.map(({ command, args }) => ({
      command,
      url: args.request.url,
      serverId: args.request.serverId,
    })),
    [
      {
        command: "transport_http",
        url: "/api/sessions?limit=2",
        serverId: null,
      },
      { command: "transport_http", url: "/api/auth/session", serverId: null },
      { command: "transport_ws_open", url: "/api/ws", serverId: null },
    ],
  );
  assert.equal(calls[0].args.request.method, "POST");
  assert.deepEqual(assets, []);

  await assert.rejects(
    client.fetch("https://external.example/api/session"),
    /External API requests/,
  );
  assert.throws(() => client.openWebSocket("tauri://localhost/apiary"), /Only API requests/);
});

test("switching to a server routes HTTP and WebSockets to that server", async () => {
  workspace.bindDesktopSnapshot(snapshot());
  const client = transport.getClientTransport();
  const pending = client.fetch("/api/sessions", { method: "POST", body: "{}" });
  workspace.bindDesktopSnapshot(
    snapshot({
      workMode: "remote_server",
      activeServerId: "server-1",
      servers: [
        { id: "server-1", label: "Server", origin: "https://server.example" },
      ],
      authStates: {
        "server-1": {
          kind: "signed_in",
          display_name: "User",
          owner: "user",
          expires_at: 1,
        },
      },
    }),
  );
  await assert.rejects(pending, /Desktop work mode changed/);
  await client.fetch("/api/sessions");
  client.openWebSocket("tauri://localhost/api/ws?session=1");
  client.openWebSocket("tauri://localhost/api/ws", undefined, "server-2");
  assert.deepEqual(
    calls.map(({ args }) => [args.request.url, args.request.serverId]),
    [
      ["https://server.example/api/sessions", "server-1"],
      ["wss://server.example/api/ws?session=1", "server-1"],
      ["wss://server.example/api/ws", "server-2"],
    ],
  );
  workspace.bindDesktopSnapshot(snapshot({ workMode: "remote_server" }));
  assert.equal(transport.getDesktopTransportBinding(), null);
});

test("bundled browser assets stay local while Windows desktop API requests are routed", async () => {
  workspace.bindDesktopSnapshot(snapshot());
  const client = transport.getClientTransport();
  assert.equal(
    await (
      await client.fetch("tauri://localhost/browser-host/split/current.json")
    ).text(),
    "asset",
  );
  await client.fetch("/plugins/current.json");
  assert.equal(calls.length, 0);

  Object.assign(globalThis, { location: new URL("http://tauri.localhost/") });
  await client.fetch("http://tauri.localhost/browser-host/split/current.json");
  await client.fetch("http://tauri.localhost/api/sessions");
  assert.equal(assets.length, 3);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].args.request.url, "/api/sessions");
});

test("web browser keeps its native fetch behavior", async () => {
  workspace.bindDesktopSnapshot(snapshot());
  Object.assign(globalThis, {
    window: { fetch: desktopWindow.fetch },
    location: new URL("https://web.example/"),
  });
  transport.resetClientTransport();
  assert.equal(transport.getDesktopTransportBinding(), null);
  const client = transport.getClientTransport();
  assert.equal(client.kind, "web");
  await client.fetch("/api/sessions");
  assert.deepEqual(assets, ["/api/sessions"]);
  assert.equal(calls.length, 0);
});

test("Tauri channel envelopes are unwrapped, ordered, and bare events still work", async () => {
  const handlers = [];
  desktopWindow.__TAURI_INTERNALS__.transformCallback = (callback) => {
    handlers.push(callback);
    return handlers.length;
  };
  try {
    workspace.bindDesktopSnapshot(snapshot());
    const client = transport.getClientTransport();
    const socket = client.openWebSocket("tauri://localhost/api/ws");
    await new Promise((resolve) => setTimeout(resolve, 0));
    assert.equal(handlers.length, 1);
    const deliver = handlers[0];
    const opened = [];
    const messages = [];
    const closed = [];
    socket.addEventListener("open", () => opened.push(socket.readyState));
    socket.addEventListener("message", (event) => messages.push(event.data));
    socket.addEventListener("close", (event) => closed.push(event.code));

    deliver({ message: { kind: "open", protocol: "microcrab" }, index: 0 });
    assert.deepEqual(opened, [1]);
    assert.equal(socket.protocol, "microcrab");

    // A large message (index 2) is fetched asynchronously and arrives before index 1.
    const large = JSON.stringify({ kind: "text", data: "large-" + "x".repeat(9000) });
    deliver({ message: new TextEncoder().encode(large).buffer, index: 2 });
    assert.deepEqual(messages, []);
    deliver({ message: JSON.stringify({ kind: "text", data: "second" }), index: 1 });
    assert.deepEqual(messages, ["second", "large-" + "x".repeat(9000)]);

    // Bare events stay supported.
    deliver({ kind: "text", data: "bare" });
    deliver({ message: { kind: "binary", dataBase64: btoa("bin") }, index: 3 });
    assert.equal(messages[2], "bare");
    assert.equal(await messages[3].text(), "bin");

    deliver({ message: { kind: "close", code: 1000, reason: "", wasClean: true }, index: 4 });
    deliver({ end: true, index: 5 });
    assert.deepEqual(closed, [1000]);
    assert.equal(socket.readyState, 3);
  } finally {
    desktopWindow.__TAURI_INTERNALS__.transformCallback = () => 1;
  }
});
