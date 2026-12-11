import type { Page } from "@playwright/test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const MAINTAINED_PLUGIN_DESCRIPTORS = new Map<
  string,
  { id: string; component: string; defaultEnabled: boolean; supersedes: string[] }
>([
  [
    "mcp-bridge",
    {
      id: "microcrab.mcp-bridge",
      component: "mcp-bridge",
      defaultEnabled: true,
      supersedes: [
        "6b56abae400bcc091aeba05944d7ef41d980579058b4587a401ffcd7b853d369",
        "036744cc7b63ff0bb431e5ab81a8e9fd562e06b2b70073f68e05d51d55d575f7",
        "71645aa1670d6ae3166d709085fdccb34a23e8d6e6aaeb1fed5717723fb51edf",
        "147f9cca848c112b056a44acdaac459593ee29e3a29c4f3d6ff10bc20cf8e2b0",
        "c9d9c401dbebbb9b51931a9411d755edaee3f37a46d0ad3ef9d04a41b4796960",
      ],
    },
  ],
  [
    "state-viewer",
    {
      id: "microcrab.state-viewer",
      component: "state-viewer",
      defaultEnabled: true,
      supersedes: [
        "781d4bd5abf1708a22936060fbe4df063590e86cd50eac9f02056a7e27fa33e5",
        "2986d8730a92e2a6a48b13fa89ec56138ca5eff4a822e23ddc18505bbd9bc73f",
      ],
    },
  ],
]);

function readFixturePluginDescriptor(componentRoot: string) {
  const metadata = readFileSync(
    resolve(componentRoot, "crates/client/plugins/fixture/Cargo.toml"),
    "utf8",
  )
    .split("[package.metadata.microcrab]")[1]
    ?.split(/\n\[/)[0];
  if (!metadata)
    throw new Error("Missing maintained plugin metadata: fixture");
  const id = /^plugin-id\s*=\s*"([^"]+)"/m.exec(metadata)?.[1];
  const component = /^component-name\s*=\s*"([^"]+)"/m.exec(metadata)?.[1];
  const enabled = /^default-enabled\s*=\s*(true|false)/m.exec(metadata)?.[1];
  if (!id || !component || !enabled)
    throw new Error("Invalid maintained plugin metadata: fixture");
  const predecessors = /supersedes\s*=\s*\[([^\]]*)\]/s.exec(metadata)?.[1];
  const supersedes = predecessors
    ? [...predecessors.matchAll(/"([a-f0-9]{64})"/g)].map(
        (match) => match[1]!,
      )
    : [];
  return { id, component, defaultEnabled: enabled === "true", supersedes };
}

/** Snapshot built maintained guests, independently of concurrently edited public pointers.
 * Build first with the outer `cargo xtask wasm plugins` command. An explicit directory
 * supports standalone checkouts and alternate outer target roots without fixed hashes.
 */
export async function maintainedPluginBundle(page: Page) {
  const componentRoot = resolve(import.meta.dirname, "../..");
  const directory = process.env.MICROCRAB_TEST_PLUGIN_DIR
    ? resolve(process.env.MICROCRAB_TEST_PLUGIN_DIR)
    : resolve(componentRoot, "../target/root-build/frontend/client-plugins");
  const assets = ["fixture", "mcp-bridge", "state-viewer"].map((name) => {
    const descriptor =
      name === "fixture"
        ? readFixturePluginDescriptor(componentRoot)
        : MAINTAINED_PLUGIN_DESCRIPTORS.get(name);
    if (!descriptor)
      throw new Error(`Missing maintained plugin descriptor: ${name}`);
    const { id, component, defaultEnabled, supersedes } = descriptor;
    const bytes = readFileSync(resolve(directory, `${component}.wasm`));
    if (
      !bytes
        .subarray(0, 8)
        .equals(Buffer.from([0, 97, 115, 109, 13, 0, 1, 0])) ||
      !bytes.includes(Buffer.from("microcrab:client-plugin/view-types@0.4.0"))
    )
      throw new Error(
        `Expected built ABI 0.4 Component: ${component}; rebuild maintained plugin assets`,
      );
    const sha256 = createHash("sha256").update(bytes).digest("hex");
    return {
      bytes,
      record: {
        id,
        file: `${id}/${sha256}/plugin.wasm`,
        sha256,
        default_enabled: defaultEnabled,
        ...(supersedes.length ? { supersedes } : {}),
      },
    };
  });
  const index = { version: 1, plugins: assets.map(({ record }) => record) };
  await page.route("**/plugins/current.json", (route) =>
    route.fulfill({
      json: index,
      headers: { "cache-control": "no-store" },
    }),
  );
  for (const { record, bytes } of assets) {
    await page.route(`**/plugins/${record.file}`, (route) =>
      route.fulfill({
        contentType: "application/wasm",
        body: bytes,
        headers: { "cache-control": "no-store" },
      }),
    );
  }
  return index;
}
