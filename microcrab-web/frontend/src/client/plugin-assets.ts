/** Client-boundary loaders for bundled WASM plugin manifest index and artifacts. */
export async function fetchPluginManifestIndex(): Promise<Response> {
  return fetch("/plugins/current.json", { cache: "no-store" });
}

export async function fetchPluginWasmResponse(file: string): Promise<Response> {
  return fetch(`/plugins/${file}`);
}
