import {
  fetchPluginManifestIndex,
  fetchPluginWasmResponse,
} from "../../client/plugin-assets";
import { LIMITS } from "../types";
import type { BundledPlugin } from "./types";

export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  return [
    ...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes.slice())),
  ]
    .map((x) => x.toString(16).padStart(2, "0"))
    .join("");
}

export async function readBundledIndex(
  assertActive: () => void,
): Promise<BundledPlugin[]> {
  assertActive();
  const response = await fetchPluginManifestIndex();
  if (!response.ok)
    throw new Error(`bundled plugin index fetch failed: ${response.status}`);
  const index = await response.json();
  assertActive();
  if (
    !index ||
    index.version !== 1 ||
    !Array.isArray(index.plugins) ||
    index.plugins.length > 64
  )
    throw new Error("invalid bundled plugin index or exceeds 64 plugins");
  const ids = new Set<string>();
  // Validate every entry before any installation can change persistent state.
  for (const item of index.plugins) {
    if (
      !item ||
      typeof item.id !== "string" ||
      !/^[a-z0-9][a-z0-9._-]{0,127}$/.test(item.id) ||
      typeof item.sha256 !== "string" ||
      !/^[a-f0-9]{64}$/.test(item.sha256) ||
      item.file !== `${item.id}/${item.sha256}/plugin.wasm` ||
      typeof item.default_enabled !== "boolean" ||
      (item.supersedes !== undefined &&
        (!Array.isArray(item.supersedes) ||
          item.supersedes.length > 16 ||
          item.supersedes.some(
            (hash: unknown) =>
              typeof hash !== "string" || !/^[a-f0-9]{64}$/.test(hash),
          )))
    )
      throw new Error(
        "invalid bundled component path/hash, default_enabled or supersedes hashes",
      );
    if (ids.has(item.id))
      throw new Error(`duplicate bundled plugin id: ${item.id}`);
    ids.add(item.id);
  }
  return index.plugins;
}

export async function fetchValidatedBundledBytes(
  item: BundledPlugin,
  assertActive: () => void,
): Promise<Uint8Array> {
  assertActive();
  const binary = await fetchPluginWasmResponse(item.file);
  if (!binary.ok)
    throw new Error(`bundled plugin fetch failed: ${item.id}: ${binary.status}`);
  const length = binary.headers.get("Content-Length");
  if (length !== null && Number(length) > LIMITS.componentBytes)
    throw new Error(`bundled plugin exceeds 16 MiB: ${item.id}`);
  const bytes = new Uint8Array(await binary.arrayBuffer());
  if (bytes.length > LIMITS.componentBytes)
    throw new Error(`bundled plugin exceeds 16 MiB: ${item.id}`);
  if ((await sha256Hex(bytes)) !== item.sha256)
    throw new Error(`bundled plugin SHA-256 mismatch: ${item.id}`);
  assertActive();
  return bytes;
}
