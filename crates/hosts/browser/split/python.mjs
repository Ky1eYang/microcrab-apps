// Only for a fresh classic Worker in the opaque execution realm. No network
// authority is available during bootstrap. Terminate this Worker on any failure.
export async function loadPython(files, { stdout, stderr } = {}) {
  const base = 'https://microcrab-runtime.invalid/pyodide/';
  const assets = new Map();
  for (const [path, bytes] of files)
    assets.set(new URL(path, new URL('/', base)).href, bytes);
  const get = url => {
    const key = new URL(url, base).href;
    if (!assets.has(key)) throw Error('Python requested an unpinned resource');
    return assets.get(key);
  };
  const nativeImport = self.importScripts.bind(self);
  self.importScripts = () => { throw Error('Unpinned script import during Python bootstrap'); };
  self.fetch = async input => {
    const url = input instanceof Request ? input.url : String(input);
    return new Response(get(url), { headers: {
      'Content-Type': url.endsWith('.wasm') ? 'application/wasm' : 'application/octet-stream',
    } });
  };
  // Preload the reviewed Emscripten factory. Disable the upstream fallback
  // dynamic imports in both pinned sources, including indirect loader paths.
  self.__denyRuntimeImport = () => { throw Error('Unexpected Python runtime import'); };
  function moduleURL(name) {
    const source = new TextDecoder('utf-8', { fatal: true }).decode(get(name))
      .replace(/\bimport\s*\(/g, 'globalThis.__denyRuntimeImport(');
    return URL.createObjectURL(new Blob([source], { type: 'text/javascript' }));
  }
  const factory = moduleURL('pyodide.asm.js');
  try { nativeImport(factory); } finally { URL.revokeObjectURL(factory); }
  const loader = moduleURL('pyodide.mjs');
  try {
    const { loadPyodide } = await import(loader);
    const python = await loadPyodide({ indexURL: base, stdout, stderr });
    if (python.version !== '0.29.3' || python.runPython('import sys; sys.version.split()[0]') !== '3.13.2')
      throw Error('Loaded Python distribution differs from the selected runtime');
    return python;
  } finally {
    URL.revokeObjectURL(loader);
  }
}
