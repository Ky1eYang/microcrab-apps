// Single-use classic Worker in the opaque execution realm.
// While idle as a standby, it holds NO workspace data, NO operation ID,
// NO credentials and NO pending requests. Discard after one invocation.
let python = null;
let started = false;
let running = false;
let httpWaiters = new Map();
let nextHttp = 0;
const encoder = new TextEncoder();
const decoder = new TextDecoder('utf-8', { fatal: true });
const MAX_OUTPUT = 1024 * 1024;
const MAX_PY_ENV_WHEEL = 32 * 1024 * 1024;

function equal(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function normalizeCwd(input) {
  if (typeof input !== 'string' || !input || input.includes('\0') || input.includes('\\')) return '/workspace';
  const parts = input.split('/').filter(Boolean);
  const stack = [];
  for (const part of parts) {
    if (part === '.') continue;
    if (part === '..') stack.pop();
    else stack.push(part);
  }
  const normalized = '/' + stack.join('/');
  if (normalized === '/workspace' || normalized.startsWith('/workspace/')) return normalized;
  if (normalized === '/work' || normalized.startsWith('/work/')) return '/workspace' + normalized;
  return '/workspace';
}

function requestBrokerHttp(req, signal) {
  signal?.throwIfAborted();
  const id = String(++nextHttp);
  const abort = () => {
    if (!httpWaiters.delete(id)) return;
    self.postMessage({ type: 'http_cancel', id });
  };
  return new Promise((resolve, reject) => {
    const cancel = () => { abort(); reject(signal.reason); };
    signal?.addEventListener('abort', cancel, { once: true });
    httpWaiters.set(id, { resolve(reply) {
      signal?.removeEventListener('abort', cancel);
      resolve(reply);
    } });
    self.postMessage({ type: 'http_request', id, request: req });
  });
}

// Install only after an invocation owns this Worker. The runtime bootstrap
// and package restoration retain the pinned, network-free loader.
async function invocationFetch(input, init) {
  const request = new Request(input, init);
  const body = request.body ? new Uint8Array(await request.arrayBuffer()) : null;
  const reply = await requestBrokerHttp({
    method: request.method, url: request.url, headers: [...request.headers], body,
    mode: request.mode, integrity: request.integrity, cache: request.cache,
  }, request.signal);
  if (reply.error) throw Error(reply.error);
  const response = new Response(reply.body, {
    status: reply.status, statusText: reply.statusText, headers: reply.headers,
  });
  Object.defineProperty(response, 'url', { value: reply.url ?? request.url });
  return response;
}

function ensureDir(FS, path) {
  const parts = path.split('/').filter(Boolean);
  let cur = '';
  for (const part of parts) {
    cur += '/' + part;
    try { FS.stat(cur); } catch { FS.mkdir(cur); }
  }
}

function snapshotWorkspace(FS) {
  const entries = new Map();
  const walk = dir => {
    let names;
    try { names = FS.readdir(dir); } catch { return; }
    for (const name of names) {
      if (name === '.' || name === '..') continue;
      const full = dir === '/' ? '/' + name : dir + '/' + name;
      let stat;
      try { stat = FS.lstat(full); } catch { continue; }
      if (FS.isDir(stat.mode)) {
        entries.set(full, { kind: 'directory', data: new Uint8Array() });
        walk(full);
      } else if (FS.isFile(stat.mode)) {
        entries.set(full, { kind: 'file', data: new Uint8Array(FS.readFile(full)) });
      }
    }
  };
  walk('/workspace');
  return entries;
}

function computeChanges(before, after) {
  const changes = [];
  for (const [path, entry] of after) {
    const prev = before.get(path);
    if (!prev || prev.kind !== entry.kind || (entry.kind === 'file' && !equal(prev.data, entry.data))) {
      changes.push({ path, kind: entry.kind, data: entry.data });
    }
  }
  for (const [path, prev] of before) {
    if (!after.has(path)) {
      changes.push({ path, kind: prev.kind, remove: true, data: new Uint8Array() });
    }
  }
  return changes;
}

function isCompatibleWheel(filename) {
  if (typeof filename !== 'string' || !filename.endsWith('.whl') || filename.includes('/') || filename.includes('\\')) return false;
  return filename.endsWith('-none-any.whl') || filename.includes('cp313-cp313-pyodide_2025_0_wasm32');
}

function parseWheelIdentity(filename) {
  const base = filename.replace(/\.whl$/, '');
  const parts = base.split('-');
  if (parts.length < 5) return null;
  const name = parts[0].toLowerCase().replace(/_/g, '-');
  const version = parts[1];
  const abi = parts.slice(2).join('-');
  return { name, version, abi };
}

async function restorePyEnv(FS, pyEnv) {
  const packages = Array.isArray(pyEnv?.packages) ? pyEnv.packages : [];
  if (!packages.length) return [];
  ensureDir(FS, '/py-env/wheels');
  const installed = [];
  const micropip = python.pyimport('micropip');
  try {
    for (const pkg of packages) {
      if (!isCompatibleWheel(pkg.filename) || !(pkg.data instanceof Uint8Array)) {
        throw Error('Incompatible or malformed stored Python wheel: ' + pkg.filename);
      }
      const target = '/py-env/wheels/' + pkg.filename;
      FS.writeFile(target, pkg.data);
      const res = micropip.install.callKwargs('emfs:' + target, { deps: false });
      if (res && typeof res.then === 'function') await res;
      installed.push({ name: pkg.name, version: pkg.version, filename: pkg.filename, sha256: pkg.sha256 });
    }
  } finally {
    micropip.destroy?.();
  }
  return installed;
}

async function handlePackageCommand(FS, cmd, args, pyEnv, stdoutWrite, stderrWrite) {
  const installed = new Map((pyEnv?.packages ?? []).map(p => [p.name, p]));
  const sub = args[0] ?? '';
  if (sub === '--version' || sub === '-V') {
    stdoutWrite('pip (micropip 0.11.0, Pyodide 0.29.3)\n');
    return { status: 0, pyEnvUpdates: [] };
  }
  if (sub === 'list' || sub === 'freeze') {
    const rows = [
      { name: 'micropip', version: '0.11.0' },
      { name: 'packaging', version: '24.2' },
      { name: 'numpy', version: '2.2.5' },
      ...[...installed.values()].map(p => ({ name: p.name, version: p.version })),
    ];
    const seen = new Set();
    for (const row of rows) {
      if (seen.has(row.name)) continue;
      seen.add(row.name);
      stdoutWrite(`${row.name}==${row.version}\n`);
    }
    return { status: 0, pyEnvUpdates: [] };
  }
  if (sub !== 'install') {
    stderrWrite(`${cmd}: unsupported subcommand '${sub}' in browser Python\n`);
    return { status: 2, pyEnvUpdates: [] };
  }
  const specs = [];
  for (let i = 1; i < args.length; i++) {
    const arg = args[i];
    if (arg === '--no-deps') continue;
    else if (arg === '-q' || arg === '--quiet') continue;
    else if (arg.startsWith('-')) {
      stderrWrite(`${cmd}: unsupported option '${arg}' in browser Python\n`);
      return { status: 2, pyEnvUpdates: [] };
    } else specs.push(arg);
  }
  if (!specs.length) {
    stderrWrite(`${cmd}: install requires at least one wheel path or package URL\n`);
    return { status: 2, pyEnvUpdates: [] };
  }
  const updates = [];
  const micropip = python.pyimport('micropip');
  try {
    ensureDir(FS, '/py-env/wheels');
    for (const spec of specs) {
      const lower = spec.toLowerCase();
      if (['numpy', 'packaging', 'micropip'].includes(lower)) {
        stdoutWrite(`Requirement already satisfied: ${lower} (bundled)\n`);
        continue;
      }
      let filename, bytes;
      if (spec.startsWith('https://')) {
        const parsed = new URL(spec);
        filename = parsed.pathname.split('/').pop() ?? '';
        if (!isCompatibleWheel(filename)) {
          stderrWrite(`${cmd}: unsupported or incompatible wheel '${filename}'\n`);
          return { status: 1, pyEnvUpdates: [] };
        }
        const reply = await requestBrokerHttp({ method: 'GET', url: spec, headers: [], follow_redirects: false, body: null });
        if (reply.error || reply.status !== 200 || !(reply.body instanceof Uint8Array)) {
          stderrWrite(`${cmd}: failed to fetch ${filename}: ${reply.error || 'HTTP ' + reply.status}\n`);
          return { status: 1, pyEnvUpdates: [] };
        }
        bytes = reply.body;
      } else {
        const path = spec.startsWith('/') ? spec : (FS.cwd() + '/' + spec);
        const normalized = normalizeCwd(path);
        const raw = path.startsWith('/workspace/') ? path : normalized;
        try {
          bytes = new Uint8Array(FS.readFile(raw));
        } catch {
          stderrWrite(`${cmd}: local wheel not found: ${spec}\n`);
          return { status: 1, pyEnvUpdates: [] };
        }
        filename = raw.split('/').pop() ?? '';
        if (!isCompatibleWheel(filename)) {
          stderrWrite(`${cmd}: incompatible wheel ABI for Pyodide 0.29.3: ${filename}\n`);
          return { status: 1, pyEnvUpdates: [] };
        }
      }
      if (bytes.byteLength === 0 || bytes.byteLength > MAX_PY_ENV_WHEEL) {
        stderrWrite(`${cmd}: wheel exceeds size limits: ${filename}\n`);
        return { status: 1, pyEnvUpdates: [] };
      }
      const identity = parseWheelIdentity(filename);
      if (!identity) {
        stderrWrite(`${cmd}: invalid wheel filename: ${filename}\n`);
        return { status: 1, pyEnvUpdates: [] };
      }
      const target = '/py-env/wheels/' + filename;
      FS.writeFile(target, bytes);
      try {
        const res = micropip.install.callKwargs('emfs:' + target, { deps: false });
        if (res && typeof res.then === 'function') await res;
      } catch (err) {
        stderrWrite(`${cmd}: failed to install ${filename}: ${err?.message ?? err}\n`);
        return { status: 1, pyEnvUpdates: [] };
      }
      updates.push({
        name: identity.name,
        version: identity.version,
        filename,
        size: bytes.byteLength,
        abi: identity.abi,
        data: bytes,
      });
    }
  } finally {
    micropip.destroy?.();
  }
  // Recreate only from explicit wheel inputs. Never resolve a dependency
  // into transient memory and then lose it on the next Worker.
  if (updates.length) {
    python.globals.set('__mc_packages', python.toPy([...installed.values(), ...updates].map(p => [p.name, p.version])));
    try {
      python.runPython(`
from importlib.metadata import distribution, PackageNotFoundError
from packaging.requirements import Requirement
from packaging.version import Version
for _name, _version in dict(__mc_packages).items():
    _dist = distribution(_name)
    if Version(_dist.version) != Version(_version):
        raise ValueError(f"Installed version differs for {_name}")
    for _raw in _dist.requires or ():
        _req = Requirement(_raw)
        if _req.marker and not _req.marker.evaluate():
            continue
        try:
            _actual = distribution(_req.name).version
        except PackageNotFoundError:
            raise ValueError(f"Include a compatible wheel for {_req} required by {_name}") from None
        if not _req.specifier.contains(_actual, prereleases=True):
            raise ValueError(f"{_name} requires {_req}, found {_actual}")
`);
    } catch (error) {
      stderrWrite(String(error.message) + '\n');
      return { status: 1, pyEnvUpdates: [] };
    }
    for (const pkg of updates) stdoutWrite(`Successfully installed ${pkg.name}-${pkg.version}\n`);
  }
  return { status: 0, pyEnvUpdates: updates };
}

async function boot({ files, pyEnv, generation }) {
  started = true;
  const loaderBytes = files.get('pyodide/python.mjs');
  if (!loaderBytes) throw Error('Missing verified python.mjs loader');
  const url = URL.createObjectURL(new Blob([loaderBytes], { type: 'text/javascript' }));
  try {
    const { loadPython } = await import(url);
    python = await loadPython(files);
  } finally {
    URL.revokeObjectURL(url);
  }
  await python.loadPackage(['packaging', 'micropip', 'numpy']);
  const FS = python.FS;
  ensureDir(FS, '/workspace');
  ensureDir(FS, '/py-env/wheels');
  await restorePyEnv(FS, pyEnv);
  self.postMessage({ type: 'ready', version: '0.29.3', python: '3.13.2', generation });
}

async function runInvocation(job) {
  if (!python || running) throw Error('Python Worker is not available for a new invocation');
  running = true;
  self.fetch = invocationFetch;
  const runId = job.run_id;
  const FS = python.FS;
  const outChunks = [];
  const errChunks = [];
  let outBytes = 0;
  let errBytes = 0;
  const pushOut = text => {
    const bytes = typeof text === 'string' ? encoder.encode(text) : text;
    if (outBytes + bytes.length > MAX_OUTPUT) throw Error('Python stdout quota exceeded');
    outChunks.push(bytes);
    outBytes += bytes.length;
  };
  const pushErr = text => {
    const bytes = typeof text === 'string' ? encoder.encode(text) : text;
    if (errBytes + bytes.length > MAX_OUTPUT) throw Error('Python stderr quota exceeded');
    errChunks.push(bytes);
    errBytes += bytes.length;
  };
  const concat = (chunks, total) => {
    const out = new Uint8Array(total);
    let offset = 0;
    for (const c of chunks) { out.set(c, offset); offset += c.length; }
    return out;
  };
  try {
    // Restore workspace snapshot cleanly before snapshotting baseline.
    for (const row of job.files ?? []) {
      if (row.kind === 'directory') ensureDir(FS, row.path);
      else {
        const parent = row.path.slice(0, row.path.lastIndexOf('/'));
        if (parent) ensureDir(FS, parent);
        FS.writeFile(row.path, row.data);
      }
    }
    const before = snapshotWorkspace(FS);
    const cwd = normalizeCwd(job.cwd);
    ensureDir(FS, cwd);
    FS.chdir(cwd);
    const argv = Array.isArray(job.argv) && job.argv.length ? job.argv : ['python3'];
    const cmd = argv[0].split('/').pop();
    const args = argv.slice(1);
    const stdinBytes = job.stdin instanceof Uint8Array ? job.stdin : new Uint8Array();
    const env = job.env && typeof job.env === 'object' ? job.env : {};

    let status = 0;
    let pyEnvUpdates = [];
    if (cmd === 'pip' || cmd === 'micropip' || (args[0] === '-m' && args[1] === 'pip')) {
      const pipArgs = cmd === 'pip' || cmd === 'micropip' ? args : args.slice(2);
      const res = await handlePackageCommand(FS, cmd, pipArgs, job.pyEnv, pushOut, pushErr);
      status = res.status;
      pyEnvUpdates = res.pyEnvUpdates;
    } else if (args[0] === '-V' || args[0] === '--version') {
      pushOut('Python 3.13.2\n');
      status = 0;
    } else {
      let mode = 'stdin', target = '', pyArgs = [];
      if (args[0] === '-c') {
        if (args.length < 2) {
          pushErr('Argument expected for the -c option\n');
          status = 2;
          mode = 'done';
        } else {
          mode = 'code';
          target = args[1];
          pyArgs = ['-c', ...args.slice(2)];
        }
      } else if (args[0] === '-m') {
        if (args.length < 2) {
          pushErr('Argument expected for the -m option\n');
          status = 2;
          mode = 'done';
        } else {
          mode = 'module';
          target = args[1];
          pyArgs = [args[1], ...args.slice(2)];
        }
      } else if (!args.length || args[0] === '-') {
        mode = 'stdin';
        pyArgs = ['-'];
      } else if (args[0].startsWith('-')) {
        pushErr(`Unknown option: ${args[0]}\n`);
        status = 2;
        mode = 'done';
      } else {
        mode = 'file';
        target = args[0];
        pyArgs = [target, ...args.slice(1)];
      }
      if (mode !== 'done') {
        const stdinText = stdinBytes.length ? decoder.decode(stdinBytes) : '';
        python.globals.set('__mc_mode', mode);
        python.globals.set('__mc_target', target);
        python.globals.set('__mc_argv', python.toPy(pyArgs));
        python.globals.set('__mc_env', python.toPy(env));
        python.globals.set('__mc_stdin', stdinText);
        python.globals.set('__mc_cwd', cwd);
        const runner = `
import ast, io, os, runpy, sys, traceback
for _k, _v in dict(__mc_env).items():
    if isinstance(_k, str) and isinstance(_v, str) and not _k.startswith("__"):
        os.environ[_k] = _v
os.chdir(__mc_cwd)
if __mc_cwd not in sys.path:
    sys.path.insert(0, __mc_cwd)
sys.argv = list(__mc_argv)
_out = io.StringIO()
_err = io.StringIO()
_old_out, _old_err, _old_in = sys.stdout, sys.stderr, sys.stdin
sys.stdout, sys.stderr, sys.stdin = _out, _err, io.StringIO(__mc_stdin)
_status = 0
try:
    _ns = {"__name__": "__main__", "__package__": None}
    if __mc_mode in ("code", "stdin"):
        _src, _filename = (__mc_target, "<string>") if __mc_mode == "code" else (__mc_stdin, "<stdin>")
        _result = eval(compile(_src, _filename, "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT), _ns)
        if _result is not None:
            await _result
    elif __mc_mode == "module":
        runpy.run_module(__mc_target, run_name="__main__", alter_sys=True)
    elif __mc_mode == "file":
        with open(__mc_target, "rb") as _f:
            _src = _f.read()
        _ns["__file__"] = __mc_target
        _result = eval(compile(_src, __mc_target, "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT), _ns)
        if _result is not None:
            await _result
except SystemExit as _e:
    if _e.code is None:
        _status = 0
    elif isinstance(_e.code, int):
        _status = _e.code
    else:
        _err.write(str(_e.code) + "\\n")
        _status = 1
except BaseException:
    traceback.print_exc(file=_err)
    _status = 1
finally:
    sys.stdout, sys.stderr, sys.stdin = _old_out, _old_err, _old_in
(_status, _out.getvalue(), _err.getvalue())
`;
        const tuple = await python.runPythonAsync(runner);
        const [code, outText, errText] = tuple.toJs();
        tuple.destroy?.();
        status = Number.isInteger(code) ? code : 1;
        if (outText) pushOut(outText);
        if (errText) pushErr(errText);
      }
    }
    const after = snapshotWorkspace(FS);
    const changes = computeChanges(before, after);
    self.postMessage({
      type: 'python_done',
      run_id: runId,
      status,
      stdout: concat(outChunks, outBytes),
      stderr: decoder.decode(concat(errChunks, errBytes)),
      changes,
      pyEnvUpdates,
    });
  } catch (error) {
    self.postMessage({
      type: 'python_done',
      run_id: runId,
      status: 1,
      stdout: new Uint8Array(),
      stderr: String(error?.message ?? error) + '\n',
      changes: [],
      pyEnvUpdates: [],
    });
  }
}

self.onmessage = async ({ data }) => {
  try {
    if (data.type === 'boot' && !started) await boot(data);
    else if (data.type === 'run' && python && !running) await runInvocation(data);
    else if (data.type === 'http_response' && httpWaiters.has(data.id)) {
      const waiter = httpWaiters.get(data.id);
      httpWaiters.delete(data.id);
      waiter.resolve(data.error ? { error: data.error, status: 0 } :
        data.response);
    }
  } catch (error) {
    self.postMessage({ type: 'failed', message: String(error?.message ?? error) });
  }
};
