import { expect, test } from "@playwright/test";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { nativeBackend } from "./native-fixture";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "../../../..");
const splitSrcDir = path.join(repoRoot, "microcrab-apps/crates/hosts/browser/split");

function crc32(buf: Buffer): number {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i];
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function buildZip(entries: Array<{ name: string; content: Buffer }>): Buffer {
  const locals: Buffer[] = [];
  const centrals: Buffer[] = [];
  let offset = 0;
  for (const { name, content } of entries) {
    const nameBuf = Buffer.from(name, "utf8");
    const crc = crc32(content);
    const local = Buffer.alloc(30 + nameBuf.length + content.length);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6);
    local.writeUInt16LE(0, 8);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(content.length, 18);
    local.writeUInt32LE(content.length, 22);
    local.writeUInt16LE(nameBuf.length, 26);
    nameBuf.copy(local, 30);
    content.copy(local, 30 + nameBuf.length);
    locals.push(local);

    const central = Buffer.alloc(46 + nameBuf.length);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x0800, 8);
    central.writeUInt16LE(0, 10);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(content.length, 20);
    central.writeUInt32LE(content.length, 24);
    central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt32LE(offset, 42);
    nameBuf.copy(central, 46);
    centrals.push(central);
    offset += local.length;
  }
  const cdSize = centrals.reduce((n, b) => n + b.length, 0);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(cdSize, 12);
  eocd.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, ...centrals, eocd]);
}

function buildWheel(name: string, version: string, code: string, requires: string[] = []): Buffer {
  const distName = name.replace(/-/g, "_");
  const distInfo = `${distName}-${version}.dist-info`;
  const metadataLines = [
    "Metadata-Version: 2.1",
    `Name: ${name}`,
    `Version: ${version}`,
    ...requires.map((r) => `Requires-Dist: ${r}`),
    "",
  ];
  const entries = [
    { name: `${distName}.py`, content: Buffer.from(code, "utf8") },
    { name: `${distInfo}/METADATA`, content: Buffer.from(metadataLines.join("\n"), "utf8") },
    { name: `${distInfo}/WHEEL`, content: Buffer.from("Wheel-Version: 1.0\nGenerator: test\nRoot-Is-Purelib: true\nTag: py3-none-any\n", "utf8") },
    { name: `${distInfo}/RECORD`, content: Buffer.from("", "utf8") },
  ];
  return buildZip(entries);
}

function sha256(buf: Buffer): string {
  return crypto.createHash("sha256").update(buf).digest("hex");
}

function findPyodideDir(): string {
  const splitOut = path.join(repoRoot, "public/browser-host/split");
  const hashDir = fs.readdirSync(splitOut).find((d) => /^[a-f0-9]{64}$/.test(d));
  if (!hashDir) throw new Error("Missing public/browser-host/split/<hash>/pyodide directory");
  return path.join(splitOut, hashDir, "pyodide");
}

test("PythonEnvPanel validates, persists, and resets repository settings", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("microcrab.ui.locale", "en"));
  await nativeBackend(page);
  await page.goto("/#session/s1");
  await page.locator(".user-card-btn").first().click();
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await dialog.getByRole("button", { name: "Data and storage", exact: true }).click();
  await dialog.getByRole("radio", { name: "Python Env" }).click();

  const pyodideInput = dialog.getByTestId("python-repo-pyodide-url");
  const lockInput = dialog.getByTestId("python-repo-lockfile-url");
  const pypiInput = dialog.getByTestId("python-repo-pypi-url");

  await pyodideInput.fill("ftp://invalid.example/pyodide/");
  await dialog.getByTestId("python-repo-save").click();
  await expect(dialog.getByRole("alert")).toContainText("http:// or https://");

  await pyodideInput.fill("https://mirror.example/pyodide/v0.29.3");
  await lockInput.fill("https://mirror.example/pyodide/custom-lock.json");
  await pypiInput.fill("https://mirror.example/simple/");
  await dialog.getByTestId("python-repo-save").click();
  await expect(dialog.getByTestId("browser-sandbox-python").getByRole("status")).toContainText("saved");

  const stored = await page.evaluate(() => JSON.parse(localStorage.getItem("microcrab.browser.pythonRepo.v1")!));
  expect(stored).toEqual({
    pyodideBaseUrl: "https://mirror.example/pyodide/v0.29.3/",
    lockfileUrl: "https://mirror.example/pyodide/custom-lock.json",
    pypiIndexUrl: "https://mirror.example/simple",
  });

  await dialog.getByTestId("python-repo-reset").click();
  await expect(pyodideInput).toHaveValue("https://cdn.jsdelivr.net/pyodide/v0.29.3/full/");
  await expect(lockInput).toHaveValue("");
  await expect(pypiInput).toHaveValue("https://pypi.org/pypi");
});

test("OpfsWorkspaceStore persists, restores, and sweeps shared_library entries", async ({ page }) => {
  await page.route("**/opfs-pyenv-harness", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: `<html><body><script type="module">
import { OpfsWorkspaceStore } from '/@fs${splitSrcDir}/opfs.mjs';
window.OpfsWorkspaceStore = OpfsWorkspaceStore;
</script></body></html>`,
    }),
  );
  await page.goto("/opfs-pyenv-harness");
  await page.waitForFunction(() => Boolean((window as any).OpfsWorkspaceStore));

  const res = await page.evaluate(async () => {
    const scope = {
      scope_version: 3,
      scope_kind: "conversation",
      backend_id: "test-backend",
      binding_id: "b-test-lib",
      conversation_id: "c-test-lib",
    };
    const store = await (window as any).OpfsWorkspaceStore.open({
      backend: "https://test.invalid",
      owner: "owner-1",
      browserId: "browser-1",
      workspaceId: "ws-1",
      conversationId: "c-test-lib",
      scope,
    });
    try {
      await store.clearPyEnv();
      const libData = new Uint8Array([0x50, 0x4b, 0x05, 0x06, ...new Array(18).fill(0)]);
      const whlData = new Uint8Array([0x50, 0x4b, 0x05, 0x06, ...new Array(18).fill(0)]);
      await store.commitPyEnv([
        {
          kind: "shared_library",
          name: "libmock",
          version: "1.2.3",
          filename: "libmock-1.2.3.zip",
          abi: "emscripten_4_0_9",
          data: libData,
        },
        {
          kind: "wheel",
          name: "mc-demo",
          version: "0.1.0",
          filename: "mc_demo-0.1.0-py3-none-any.whl",
          data: whlData,
        },
        {
          kind: "wheel",
          name: "ruamel-yaml",
          version: "0.18.10",
          filename: "ruamel.yaml-0.18.10-py3-none-any.whl",
          data: whlData,
        },
      ]);
      const listing = await store.listPyEnv();
      const restored = await store.pyEnv();
      await store.clearPyEnv();
      const afterClear = await store.listPyEnv();
      return {
        listingKinds: listing.packages.map((p: any) => [p.name, p.kind]),
        restoredKinds: restored.packages.map((p: any) => [p.name, p.kind, p.data.byteLength]),
        afterClearCount: afterClear.count,
      };
    } finally {
      await store.close();
    }
  });
  expect(res.listingKinds).toEqual([
    ["libmock", "shared_library"],
    ["mc-demo", "wheel"],
    ["ruamel-yaml", "wheel"],
  ]);
  expect(res.restoredKinds).toEqual([
    ["libmock", "shared_library", 22],
    ["mc-demo", "wheel", 22],
    ["ruamel-yaml", "wheel", 22],
  ]);
  expect(res.afterClearCount).toBe(0);
});

test("Real Pyodide Worker resolves lockfile shared_library, PyPI JSON/Simple deps, rejects bad SHA-256, restores offline, and runs Wisp socket/urllib shim", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const pyodideDir = findPyodideDir();
  const libZip = buildZip([{ name: "libmock_marker.txt", content: Buffer.from("dynlib-ok", "utf8") }]);
  const lockPkgWhl = buildWheel("mclockpkg", "1.0.0", "VALUE = 'lock-with-shared-lib'\n");
  const badShaWhl = buildWheel("mcbadsha", "1.0.0", "VALUE = 'bad'\n");
  const jsonDepWhl = buildWheel("mcjsondep", "1.0.0", "DEP_VAL = 42\n");
  const jsonTopWhl = buildWheel(
    "mcjsontop",
    "2.0.0",
    "import mcjsondep\nTOTAL = mcjsondep.DEP_VAL + 8\n",
    ["mcjsondep>=1.0.0"],
  );
  const jsonTopWhlV3 = buildWheel(
    "mcjsontop",
    "3.0.0",
    "import mcjsondep\nTOTAL = mcjsondep.DEP_VAL + 58\n",
    ["mcjsondep>=1.0.0"],
  );
  const nodepsWhl = buildWheel("mcnodeps", "1.0.0", "OK = True\n", ["nonexistent-dep>=1.0"]);
  // Give mccpython a non-matching .dist-info so Pyodide's unpack_buffer succeeds while distribution('mccpython') raises PackageNotFoundError (exercises B1).
  const cpythonWhl = buildZip([
    { name: "mccpython.py", content: Buffer.from("TAG = 'cp-ok'\n", "utf8") },
    { name: "mccpython_internal-1.0.0.dist-info/METADATA", content: Buffer.from("Metadata-Version: 2.1\nName: mccpython-internal\nVersion: 1.0.0\n\n", "utf8") },
    { name: "mccpython_internal-1.0.0.dist-info/WHEEL", content: Buffer.from("Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: cp313-cp313-pyodide_2025_0_wasm32\n", "utf8") },
    { name: "mccpython_internal-1.0.0.dist-info/RECORD", content: Buffer.from("", "utf8") },
  ]);
  const simpleWhl = buildWheel("mcsimple", "0.5.0", "MSG = 'from-simple'\n");
  const simplePy2Whl = buildWheel("mcpy2only", "1.0.0", "BAD = True\n");
  const stableWhl = buildWheel("mcstab", "1.0.0", "VER = 'stable'\n");
  const preWhl = buildWheel("mcstab", "2.0.0a1", "VER = 'pre'\n");
  const abi3Whl = buildWheel("mcabi3", "1.0.0", "ABI = 'cp36-abi3-ok'\n");

  const lockJson = {
    info: {
      abi_version: "2025_0",
      arch: "wasm32",
      platform: "emscripten_4_0_9",
      python: "3.13.2",
      version: "0.28.0.dev0",
    },
    packages: {
      libmock: {
        name: "libmock",
        version: "1.0.0",
        file_name: "libmock-1.0.0.zip",
        install_dir: "dynlib",
        package_type: "shared_library",
        imports: [],
        depends: [],
        sha256: sha256(libZip),
      },
      mclockpkg: {
        name: "mclockpkg",
        version: "1.0.0",
        file_name: "mclockpkg-1.0.0-py3-none-any.whl",
        install_dir: "site",
        package_type: "package",
        imports: ["mclockpkg"],
        depends: ["libmock"],
        sha256: sha256(lockPkgWhl),
      },
      mcbadsha: {
        name: "mcbadsha",
        version: "1.0.0",
        file_name: "mcbadsha-1.0.0-py3-none-any.whl",
        install_dir: "site",
        package_type: "package",
        imports: ["mcbadsha"],
        depends: [],
        sha256: "0".repeat(64),
      },
      mcmissingsha: {
        name: "mcmissingsha",
        version: "1.0.0",
        file_name: "mcmissingsha-1.0.0-py3-none-any.whl",
        install_dir: "site",
        package_type: "package",
        imports: ["mcmissingsha"],
        depends: [],
      },
      mctraversal: {
        name: "mctraversal",
        version: "1.0.0",
        file_name: "../evil.whl",
        install_dir: "site",
        package_type: "package",
        imports: [],
        depends: [],
        sha256: sha256(badShaWhl),
      },
      mccpython: {
        name: "mccpython",
        version: "1.0.0",
        file_name: "mccpython-1.0.0-cp313-cp313-pyodide_2025_0_wasm32.whl",
        install_dir: "site",
        package_type: "cpython_module",
        imports: ["mccpython"],
        depends: [],
        sha256: sha256(cpythonWhl),
      },
    },
  };

  let mirrorPort = 0;
  const mockServer = http.createServer((req, res) => {
    const u = req.url ?? "/";
    if (u === "/pyodide/custom-lock.json") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify(lockJson));
      return;
    }
    if (u === "/pyodide/libmock-1.0.0.zip") {
      res.writeHead(200, { "content-type": "application/zip" });
      res.end(libZip);
      return;
    }
    if (u === "/pyodide/mclockpkg-1.0.0-py3-none-any.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(lockPkgWhl);
      return;
    }
    if (u === "/pyodide/mcbadsha-1.0.0-py3-none-any.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(badShaWhl);
      return;
    }
    if (u === "/pyodide/mccpython-1.0.0-cp313-cp313-pyodide_2025_0_wasm32.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(cpythonWhl);
      return;
    }
    if (u === "/pypi/mcjsontop/json") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        info: { name: "mcjsontop", version: "3.0.0" },
        releases: {
          "2.0.0": [{
            packagetype: "bdist_wheel",
            filename: "mcjsontop-2.0.0-py3-none-any.whl",
            url: `http://127.0.0.1:${mirrorPort}/wheels/mcjsontop-2.0.0-py3-none-any.whl`,
            digests: { sha256: sha256(jsonTopWhl) },
            requires_python: ">=3.10",
            yanked: false,
          }],
          "3.0.0": [{
            packagetype: "bdist_wheel",
            filename: "mcjsontop-3.0.0-py3-none-any.whl",
            url: `http://127.0.0.1:${mirrorPort}/wheels/mcjsontop-3.0.0-py3-none-any.whl`,
            digests: { sha256: sha256(jsonTopWhlV3) },
            requires_python: ">=3.10",
            yanked: false,
          }],
        },
      }));
      return;
    }
    if (u === "/pypi/mcnodeps/json") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        info: { name: "mcnodeps", version: "1.0.0" },
        releases: {
          "1.0.0": [{
            packagetype: "bdist_wheel",
            filename: "mcnodeps-1.0.0-py3-none-any.whl",
            url: `http://127.0.0.1:${mirrorPort}/wheels/mcnodeps-1.0.0-py3-none-any.whl`,
            digests: { sha256: sha256(nodepsWhl) },
            requires_python: ">=3.10",
            yanked: false,
          }],
        },
      }));
      return;
    }
    if (u === "/pypi/mcpy2only/json") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        info: { name: "mcpy2only", version: "1.0.0" },
        releases: {
          "1.0.0": [{
            packagetype: "bdist_wheel",
            filename: "mcpy2only-1.0.0-py2-none-any.whl",
            url: `http://127.0.0.1:${mirrorPort}/wheels/mcpy2only-1.0.0-py2-none-any.whl`,
            digests: { sha256: sha256(simplePy2Whl) },
            yanked: false,
          }],
        },
      }));
      return;
    }
    if (u === "/pypi/mcstab/json") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        info: { name: "mcstab", version: "1.0.0" },
        releases: {
          "1.0.0": [{
            packagetype: "bdist_wheel",
            filename: "mcstab-1.0.0-py3-none-any.whl",
            url: `http://127.0.0.1:${mirrorPort}/wheels/mcstab-1.0.0-py3-none-any.whl`,
            digests: { sha256: sha256(stableWhl) },
            yanked: false,
          }],
          "2.0.0a1": [{
            packagetype: "bdist_wheel",
            filename: "mcstab-2.0.0a1-py3-none-any.whl",
            url: `http://127.0.0.1:${mirrorPort}/wheels/mcstab-2.0.0a1-py3-none-any.whl`,
            digests: { sha256: sha256(preWhl) },
            yanked: false,
          }],
        },
      }));
      return;
    }
    if (u === "/wheels/mcjsontop-3.0.0-py3-none-any.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(jsonTopWhlV3);
      return;
    }
    if (u === "/wheels/mcnodeps-1.0.0-py3-none-any.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(nodepsWhl);
      return;
    }
    if (u === "/wheels/mcstab-1.0.0-py3-none-any.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(stableWhl);
      return;
    }
    if (u === "/pypi/mcabi3/json") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        info: { name: "mcabi3", version: "1.0.0" },
        releases: {
          "1.0.0": [{
            packagetype: "bdist_wheel",
            filename: "mcabi3-1.0.0-cp36-abi3-pyodide_2025_0_wasm32.whl",
            url: `http://127.0.0.1:${mirrorPort}/wheels/mcabi3-1.0.0-cp36-abi3-pyodide_2025_0_wasm32.whl`,
            digests: { sha256: sha256(abi3Whl) },
            requires_python: ">=3.10",
            yanked: false,
          }],
        },
      }));
      return;
    }
    if (u === "/wheels/mcabi3-1.0.0-cp36-abi3-pyodide_2025_0_wasm32.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(abi3Whl);
      return;
    }
    if (u === "/pypi/mcjsondep/json") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        info: { name: "mcjsondep", version: "1.0.0" },
        releases: {
          "1.0.0": [{
            packagetype: "bdist_wheel",
            filename: "mcjsondep-1.0.0-py3-none-any.whl",
            url: `http://127.0.0.1:${mirrorPort}/wheels/mcjsondep-1.0.0-py3-none-any.whl`,
            digests: { sha256: sha256(jsonDepWhl) },
            requires_python: ">=3.10",
            yanked: false,
          }],
        },
      }));
      return;
    }
    if (u === "/simple/mcsimple/") {
      res.writeHead(200, { "content-type": "text/html" });
      res.end(`<html><body><a href="http://127.0.0.1:${mirrorPort}/wheels/mcsimple-0.5.0-py3-none-any.whl#sha256=${sha256(simpleWhl)}">mcsimple-0.5.0-py3-none-any.whl</a></body></html>`);
      return;
    }
    if (u === "/wheels/mcjsontop-2.0.0-py3-none-any.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(jsonTopWhl);
      return;
    }
    if (u === "/wheels/mcjsondep-1.0.0-py3-none-any.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(jsonDepWhl);
      return;
    }
    if (u === "/wheels/mcsimple-0.5.0-py3-none-any.whl") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(simpleWhl);
      return;
    }
    if (u === "/py-http-body") {
      const body = "B".repeat(20_000);
      res.writeHead(200, { "content-type": "text/plain", "content-length": String(body.length) });
      res.end(body);
      return;
    }
    res.writeHead(404);
    res.end("not found");
  });
  await new Promise<void>((resolve) => mockServer.listen(0, "127.0.0.1", resolve));
  mirrorPort = (mockServer.address() as net.AddressInfo).port;

  // Serve real Pyodide assets + live python.mjs & python-worker.mjs via Playwright route.
  await page.route("**/__test_py_assets__/**", async (route) => {
    const rel = new URL(route.request().url()).pathname.replace("/__test_py_assets__/", "");
    const filePath =
      rel === "python.mjs" || rel === "python-worker.mjs"
        ? path.join(splitSrcDir, rel)
        : path.join(pyodideDir, rel);
    if (!fs.existsSync(filePath)) {
      await route.fulfill({ status: 404, body: "missing" });
      return;
    }
    const contentType = rel.endsWith(".wasm")
      ? "application/wasm"
      : rel.endsWith(".js") || rel.endsWith(".mjs")
        ? "text/javascript"
        : "application/octet-stream";
    await route.fulfill({ status: 200, contentType, body: fs.readFileSync(filePath) });
  });
  // Proxy mock repo requests inside page.evaluate via Node fetch to bypass CORS cleanly in test harness.
  await page.exposeFunction("__mockRepoFetch", async (req: { url: string; method?: string }) => {
    const resp = await fetch(req.url, { method: req.method ?? "GET" });
    const body = Array.from(new Uint8Array(await resp.arrayBuffer()));
    const headers: [string, string][] = [];
    resp.headers.forEach((v, k) => headers.push([k, v]));
    return { status: resp.status, statusText: resp.statusText, url: resp.url, headers, body };
  });
  await page.exposeFunction("__mockTcp", async (op: any) => {
    // Minimal real TCP bridge backed by Node net.Socket for testing WISP_SOCKET_SHIM in real Pyodide.
    const g = globalThis as any;
    g.__pwTcpSockets ??= new Map<number, { sock: net.Socket; queue: Buffer[]; eof: boolean; waiters: Array<() => void> }>();
    g.__pwNextTcp ??= 1;
    const sockets: Map<number, any> = g.__pwTcpSockets;
    if (op.type === "tcp_open") {
      const handle = g.__pwNextTcp++;
      const sock = net.connect(op.request.port, op.request.host);
      await new Promise<void>((resolve, reject) => {
        sock.once("connect", resolve);
        sock.once("error", reject);
      });
      const st = { sock, queue: [] as Buffer[], eof: false, waiters: [] as Array<() => void> };
      const wake = () => { while (st.waiters.length) st.waiters.shift()!(); };
      sock.on("data", (d) => { st.queue.push(Buffer.isBuffer(d) ? d : Buffer.from(d)); wake(); });
      sock.on("end", () => { st.eof = true; wake(); });
      sock.on("close", () => { st.eof = true; wake(); });
      sockets.set(handle, st);
      return { ok: true, handle };
    }
    const st = sockets.get(op.handle);
    if (!st) return { ok: true, data: [], eof: true, readable: true };
    if (op.type === "tcp_write") {
      await new Promise<void>((resolve, reject) => st.sock.write(Buffer.from(op.data), (e?: Error | null) => (e ? reject(e) : resolve())));
      return { ok: true, written: op.data.length };
    }
    if (op.type === "tcp_peek") {
      return { ok: true, readable: st.eof || st.queue.length > 0 };
    }
    if (op.type === "tcp_shutdown_write") {
      st.sock.end();
      return { ok: true };
    }
    if (op.type === "tcp_close") {
      st.sock.destroy();
      sockets.delete(op.handle);
      return { ok: true };
    }
    if (op.type === "tcp_read") {
      if (st.queue.length === 0 && !st.eof) {
        if (op.timeout_ms === 0) return { ok: false, code: "again", error: "would block" };
        await new Promise<void>((resolve) => st.waiters.push(resolve));
      }
      if (st.queue.length === 0) return { ok: true, data: [], eof: true };
      const first = st.queue.shift()!;
      if (first.length <= op.max_bytes) return { ok: true, data: Array.from(first), eof: false };
      st.queue.unshift(first.subarray(op.max_bytes));
      return { ok: true, data: Array.from(first.subarray(0, op.max_bytes)), eof: false };
    }
    return { ok: false, error: "unknown tcp op" };
  });

  await page.route("**/py-worker-harness", (route) =>
    route.fulfill({ contentType: "text/html", body: "<html><body></body></html>" }),
  );
  await page.goto("/py-worker-harness");

  try {
    const out = await page.evaluate(async ({ mirrorPort }) => {
      const assetNames = [
        "python.mjs",
        "python-worker.mjs",
        "pyodide.mjs",
        "pyodide.asm.js",
        "pyodide.asm.wasm",
        "python_stdlib.zip",
        "pyodide-lock.json",
        "micropip-0.11.0-py3-none-any.whl",
        "packaging-24.2-py3-none-any.whl",
        "numpy-2.2.5-cp313-cp313-pyodide_2025_0_wasm32.whl",
      ];
      const files = new Map<string, Uint8Array>();
      for (const name of assetNames) {
        const resp = await fetch(`/__test_py_assets__/${name}`);
        files.set(`pyodide/${name}`, new Uint8Array(await resp.arrayBuffer()));
      }
      const workerCode = new TextDecoder().decode(files.get("pyodide/python-worker.mjs")!);
      async function spawn(label: string, pyEnv: { generation: number; packages: any[] }, allowHttp: boolean) {
        const url = URL.createObjectURL(new Blob([workerCode], { type: "text/javascript" }));
        const worker = new Worker(url);
        let httpCalls = 0;
        let runSeq = 0;
        const waiters = new Map<number, { resolve: (msg: any) => void; reject: (err: Error) => void }>();
        let rejectReady: ((err: Error) => void) | null = null;
        const failAll = (msg: string) => {
          const err = Error(`[stage=${label}] ${msg}`);
          rejectReady?.(err);
          rejectReady = null;
          for (const w of waiters.values()) w.reject(err);
          waiters.clear();
        };
        worker.onerror = (ev) => {
          failAll(`worker error: ${ev.message || "unknown"}`);
        };
        const ready = new Promise<void>((resolve, reject) => {
          rejectReady = reject;
          worker.onmessage = async ({ data }) => {
            try {
              if (data.type === "ready") {
                rejectReady = null;
                resolve();
              } else if (data.type === "failed") {
                failAll(String(data.message ?? "worker failed"));
              } else if (data.type === "python_done") {
                const w = waiters.get(data.run_id);
                waiters.delete(data.run_id);
                w?.resolve(data);
              } else if (data.type === "http_request") {
                httpCalls++;
                if (!allowHttp) {
                  worker.postMessage({ type: "http_response", id: data.id, error: "Network forbidden in offline restore" });
                  return;
                }
                const r = await (window as any).__mockRepoFetch({ url: data.request.url, method: data.request.method });
                worker.postMessage({
                  type: "http_response",
                  id: data.id,
                  response: { ...r, body: new Uint8Array(r.body) },
                });
              } else if (typeof data.type === "string" && data.type.startsWith("tcp_")) {
                const r = await (window as any).__mockTcp({
                  ...data,
                  data: data.data ? Array.from(data.data) : undefined,
                });
                worker.postMessage({
                  type: "tcp_response",
                  id: data.id,
                  ...r,
                  data: r.data ? new Uint8Array(r.data) : undefined,
                });
              }
            } catch (err: any) {
              failAll(`onmessage error: ${err?.message ?? err}`);
            }
          };
        });
        worker.postMessage({ type: "boot", files, pyEnv, generation: pyEnv.generation });
        await ready;
        return {
          getHttpCalls: () => httpCalls,
          run: (argv: string[], pythonRepo: any, wispActive = true) =>
            new Promise<any>((resolve, reject) => {
              const run_id = ++runSeq;
              waiters.set(run_id, { resolve, reject });
              worker.postMessage({
                type: "run",
                run_id,
                argv,
                cwd: "/workspace",
                env: {},
                stdin: new Uint8Array(),
                files: [],
                pyEnv,
                wispActive,
                pythonRepo,
              });
            }),
          terminate: () => {
            worker.terminate();
            URL.revokeObjectURL(url);
          },
        };
      }

      const jsonRepo = {
        pyodideBaseUrl: `http://127.0.0.1:${mirrorPort}/pyodide/`,
        lockfileUrl: `http://127.0.0.1:${mirrorPort}/pyodide/custom-lock.json`,
        pypiIndexUrl: `http://127.0.0.1:${mirrorPort}/pypi`,
      };
      const simpleRepo = {
        pyodideBaseUrl: `http://127.0.0.1:${mirrorPort}/pyodide/`,
        lockfileUrl: `http://127.0.0.1:${mirrorPort}/pyodide/custom-lock.json`,
        pypiIndexUrl: `http://127.0.0.1:${mirrorPort}/simple`,
      };

      const runOnce = async (label: string, argv: string[], repo: any, pyEnv: { generation: number; packages: any[] }, allowHttp = true, wisp = true) => {
        const w = await spawn(label, pyEnv, allowHttp);
        try {
          const r = await w.run(argv, repo, wisp);
          return { ...r, httpCalls: w.getHttpCalls() };
        } finally {
          w.terminate();
        }
      };

      const baseCheck = await runOnce(
        "w1",
        [
          "python3",
          "-c",
          [
            "import pyodide_js, micropip",
            "from micropip._compat._compat_in_pyodide import CompatibilityInPyodide as C",
            "print(pyodide_js._api.config.packageBaseUrl, pyodide_js._api.packageManager.installBaseUrl, pyodide_js.lockfileBaseUrl, C.lockfile_base_url)",
          ].join("\n"),
        ],
        jsonRepo,
        { generation: 0, packages: [] },
        true,
        false,
      );
      const mpLockInstall = await runOnce(
        "wMpLock",
        [
          "python3",
          "-c",
          "import micropip; await micropip.install('mclockpkg'); import mclockpkg; print(mclockpkg.VALUE)",
        ],
        jsonRepo,
        { generation: 0, packages: [] },
        true,
        false,
      );
      const abi3Install = await runOnce("wAbi3", ["pip", "install", "mcabi3"], jsonRepo, { generation: 0, packages: [] });
      const badSha = await runOnce("wBad", ["pip", "install", "mcbadsha"], jsonRepo, { generation: 0, packages: [] });
      const lockInstall = await runOnce("wLock", ["pip", "install", "mclockpkg"], jsonRepo, { generation: 0, packages: [] });
      const jsonInstall = await runOnce("wJson", ["pip", "install", "mcjsontop==2.0.0"], jsonRepo, { generation: 1, packages: lockInstall.pyEnvUpdates });

      const allPkgs = [...lockInstall.pyEnvUpdates, ...jsonInstall.pyEnvUpdates];
      const upgInstall = await runOnce("wUpg", ["pip", "install", "--upgrade", "mcjsontop"], jsonRepo, { generation: 2, packages: allPkgs });
      const missingSha = await runOnce("wMissSha", ["pip", "install", "mcmissingsha"], jsonRepo, { generation: 2, packages: allPkgs });
      const traversalRes = await runOnce("wTrav", ["pip", "install", "mctraversal"], jsonRepo, { generation: 2, packages: allPkgs });
      const py2Reject = await runOnce("wPy2", ["pip", "install", "mcpy2only"], jsonRepo, { generation: 2, packages: allPkgs });
      const stablePick = await runOnce("wStab", ["pip", "install", "mcstab"], jsonRepo, { generation: 2, packages: allPkgs });
      const noDepsOk = await runOnce("wNoDeps", ["pip", "install", "--no-deps", "mcnodeps"], jsonRepo, { generation: 2, packages: allPkgs });
      const cpInstall = await runOnce("wCp", ["pip", "install", "mccpython"], jsonRepo, { generation: 2, packages: allPkgs });

      // B1: install another wheel AFTER cpython_module is already persisted in /py-env
      const simpleInstall = await runOnce("wAfterCp", ["pip", "install", "mcsimple"], simpleRepo, { generation: 3, packages: [...allPkgs, ...cpInstall.pyEnvUpdates] });

      const upgradedMap = new Map<string, any>();
      for (const p of [...allPkgs, ...upgInstall.pyEnvUpdates, ...simpleInstall.pyEnvUpdates]) {
        upgradedMap.set(p.name, p);
      }
      const finalPkgs = [...upgradedMap.values()];
      const offlineRun = await runOnce(
        "wOffline",
        [
          "python3",
          "-c",
          "import mclockpkg, mcjsontop, mcsimple, pyodide_js; print(mclockpkg.VALUE, mcjsontop.TOTAL, mcsimple.MSG, 'libmock' in pyodide_js.loadedPackages.to_py())",
        ],
        jsonRepo,
        { generation: 4, packages: finalPkgs },
        false,
        false,
      );
      const offlineHttpCalls = offlineRun.httpCalls;

      const wShim = await spawn("wShim", { generation: 0, packages: [] }, true);
      const shimRun = await wShim.run(
        [
          "python3",
          "-c",
          [
            "import selectors, socket, ssl, urllib.request",
            "assert hasattr(ssl, '_create_default_https_context')",
            "assert hasattr(ssl, 'TLSVersion') and hasattr(ssl, 'VerifyMode')",
            "ctx = ssl.create_default_context()",
            "assert hasattr(ctx, 'hostname_checks_common_name')",
            `s = socket.create_connection(('127.0.0.1', ${mirrorPort}), timeout=5)`,
            "buf = bytearray(0)",
            "assert s.recv_into(buf, 0) == 0",
            "s.setblocking(False)",
            "try:",
            "    s.recv(4)",
            "    raise AssertionError('expected BlockingIOError')",
            "except BlockingIOError:",
            "    pass",
            "sel = selectors.DefaultSelector()",
            "sel.register(s, selectors.EVENT_READ)",
            "assert sel.select(timeout=0) == []",
            "sel.modify(s, selectors.EVENT_WRITE)",
            "assert len(sel.select(timeout=0)) == 1",
            "sel.close()",
            "s.close()",
            `with urllib.request.urlopen('http://127.0.0.1:${mirrorPort}/py-http-body') as r:`,
            "    body = r.read().decode()",
            "print(len(body), body[0], body[-1])",
          ].join("\n"),
        ],
        jsonRepo,
        true,
      );
      wShim.terminate();

      const dec = new TextDecoder();
      return {
        baseOut: dec.decode(baseCheck.stdout).trim(),
        baseErr: baseCheck.stderr,
        mpLockStatus: mpLockInstall.status,
        mpLockErr: mpLockInstall.stderr,
        mpLockOut: dec.decode(mpLockInstall.stdout).trim(),
        abi3Status: abi3Install.status,
        abi3Err: abi3Install.stderr,
        badShaStatus: badSha.status,
        badShaErr: badSha.stderr,
        lockStatus: lockInstall.status,
        lockErr: lockInstall.stderr,
        lockKinds: lockInstall.pyEnvUpdates.map((p: any) => [p.name, p.kind]),
        jsonStatus: jsonInstall.status,
        jsonErr: jsonInstall.stderr,
        jsonNames: jsonInstall.pyEnvUpdates.map((p: any) => p.name).sort(),
        upgStatus: upgInstall.status,
        upgErr: upgInstall.stderr,
        missingShaStatus: missingSha.status,
        missingShaErr: missingSha.stderr,
        traversalStatus: traversalRes.status,
        traversalErr: traversalRes.stderr,
        py2Status: py2Reject.status,
        stableVer: stablePick.pyEnvUpdates?.[0]?.version ?? null,
        noDepsStatus: noDepsOk.status,
        noDepsErr: noDepsOk.stderr,
        cpStatus: cpInstall.status,
        cpErr: cpInstall.stderr,
        simpleStatus: simpleInstall.status,
        simpleErr: simpleInstall.stderr,
        offlineStatus: offlineRun.status,
        offlineErr: offlineRun.stderr,
        offlineOut: dec.decode(offlineRun.stdout).trim(),
        offlineHttpCalls,
        shimStatus: shimRun.status,
        shimErr: shimRun.stderr,
        shimOut: dec.decode(shimRun.stdout).trim(),
      };
    }, { mirrorPort });

    expect(out.baseErr).toBe("");
    const baseUrl = `http://127.0.0.1:${mirrorPort}/pyodide/`;
    expect(out.baseOut).toBe(`${baseUrl} ${baseUrl} ${baseUrl} ${baseUrl}`);
    expect(out.mpLockErr).toBe("");
    expect(out.mpLockStatus).toBe(0);
    expect(out.mpLockOut).toBe("lock-with-shared-lib");
    expect(out.abi3Err).toBe("");
    expect(out.abi3Status).toBe(0);
    expect(out.badShaStatus).toBe(1);
    expect(out.badShaErr).toContain("SHA-256 mismatch");
    expect(out.lockErr).toBe("");
    expect(out.lockStatus).toBe(0);
    expect(out.lockKinds).toEqual([
      ["mclockpkg", "wheel"],
      ["libmock", "shared_library"],
    ]);
    expect(out.jsonErr).toBe("");
    expect(out.jsonStatus).toBe(0);
    expect(out.jsonNames).toEqual(["mcjsondep", "mcjsontop"]);
    expect(out.upgErr).toBe("");
    expect(out.upgStatus).toBe(0);
    expect(out.missingShaStatus).toBe(1);
    expect(out.missingShaErr).toContain("missing valid SHA-256");
    expect(out.traversalStatus).toBe(1);
    expect(out.traversalErr).toContain("unsafe");
    expect(out.py2Status).toBe(1);
    expect(out.stableVer).toBe("1.0.0");
    expect(out.noDepsErr).toBe("");
    expect(out.noDepsStatus).toBe(0);
    expect(out.cpErr).toBe("");
    expect(out.cpStatus).toBe(0);
    expect(out.simpleErr).toBe("");
    expect(out.simpleStatus).toBe(0);
    expect(out.offlineErr).toBe("");
    expect(out.offlineStatus).toBe(0);
    expect(out.offlineOut).toBe("lock-with-shared-lib 100 from-simple True");
    expect(out.offlineHttpCalls).toBe(0);
    expect(out.shimErr).toBe("");
    expect(out.shimStatus).toBe(0);
    expect(out.shimOut).toBe("20000 B B");
  } finally {
    await new Promise<void>((resolve) => mockServer.close(() => resolve()));
  }
});
