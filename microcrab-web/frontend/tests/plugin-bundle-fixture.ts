import type { Page } from "@playwright/test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const MAINTAINED_PLUGIN_DESCRIPTORS = new Map<
  string,
  {
    id: string;
    component: string;
    defaultEnabled: boolean;
  }
>([
  [
    "mcp-bridge",
    {
      id: "microcrab.mcp-bridge",
      component: "mcp-bridge",
      defaultEnabled: true,
    },
  ],
  [
    "variables-injector",
    {
      id: "microcrab.variables-injector",
      component: "variables-injector",
      defaultEnabled: true,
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
  if (!metadata) throw new Error("Missing maintained plugin metadata: fixture");
  const id = /^plugin-id\s*=\s*"([^"]+)"/m.exec(metadata)?.[1];
  const component = /^component-name\s*=\s*"([^"]+)"/m.exec(metadata)?.[1];
  const enabled = /^default-enabled\s*=\s*(true|false)/m.exec(metadata)?.[1];
  if (!id || !component || !enabled)
    throw new Error("Invalid maintained plugin metadata: fixture");
  return { id, component, defaultEnabled: enabled === "true" };
}

export function readBuiltPlugin(component: string) {
  const directory = process.env.MICROCRAB_TEST_PLUGIN_DIR
    ? resolve(process.env.MICROCRAB_TEST_PLUGIN_DIR)
    : resolve(
        import.meta.dirname,
        "../../../../target/root-build/frontend/client-plugins",
      );
  return readFileSync(resolve(directory, `${component}.wasm`));
}

/** Snapshot built maintained guests, independently of concurrently edited public pointers.
 * Use the assembled Zig Components and Rust behavioral fixture from the outer build. An explicit directory
 * supports standalone checkouts and alternate outer target roots without fixed hashes.
 */
export async function maintainedPluginBundle(page: Page) {
  const componentRoot = resolve(import.meta.dirname, "../..");
  const assets = ["fixture", "mcp-bridge", "variables-injector"].map((name) => {
    const descriptor =
      name === "fixture"
        ? readFixturePluginDescriptor(componentRoot)
        : MAINTAINED_PLUGIN_DESCRIPTORS.get(name);
    if (!descriptor)
      throw new Error(`Missing maintained plugin descriptor: ${name}`);
    const { id, component, defaultEnabled } = descriptor;
    const bytes = readBuiltPlugin(component);
    if (
      !bytes
        .subarray(0, 8)
        .equals(Buffer.from([0, 97, 115, 109, 13, 0, 1, 0])) ||
      (!bytes.includes(
        Buffer.from("microcrab:client-plugin/view-types@0.4.0"),
      ) &&
        !bytes.includes(
          Buffer.from("microcrab:client-plugin/view-types@0.4.1"),
        ))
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
