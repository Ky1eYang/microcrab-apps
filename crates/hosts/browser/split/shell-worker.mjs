// One job in an opaque classic Worker. Only verified bytes enter this realm.
let shell, pending, runId, initial, nextRequest = 0;
const send = message => self.postMessage({ ...message, run_id: runId });
const utf8 = new TextEncoder();

let limits, batch = [], batchBytes = 0;
function checkpoint({ path, directory, remove, last, body }) {
  if (!runId || pending) throw Error('Unexpected workspace checkpoint');
  const previous = initial.get(path);
  const kind = directory ? 'directory' : 'file';
  if (remove ? previous : previous?.kind !== kind || !equal(previous.data, body)) {
    batchBytes += body.length;
    if (body.length > limits.maxFile || batchBytes > limits.maxBytes || batch.length >= limits.maxFiles * 2)
      throw Error('Shell checkpoint exceeds workspace limits');
    batch.push(remove ? { path, remove } : { path, kind, data: body });
  }
  if (!last || !batch.length) return { status: 0 };
  return new Promise(resolve => {
    const id = String(++nextRequest);
    pending = { id, resolve };
    send({ type: 'workspace_checkpoint', id, changes: batch });
  });
}

// Page one committed change set across bounded Asyncify replies. No page
// request enters the Python dispatcher or re-executes the original command.
let remaining;
function deltaPage() {
  if (!remaining?.length) throw Error('Unexpected Python delta request');
  const files = [], chunks = [];
  let bytes = 0, meta = 128;
  for (const row of remaining) {
    const len = row.remove ? 0 : row.data.length;
    const file = { path: row.path, directory: row.kind === 'directory', remove: !!row.remove, len };
    const cost = utf8.encode(JSON.stringify(file)).length + 1;
    if (bytes + len > 4 * 1024 * 1024 || meta + cost > 128 * 1024) break;
    meta += cost;
    bytes += len;
    files.push(file);
    if (len) chunks.push(row.data);
  }
  if (!files.length) throw Error('Committed Python change exceeds a shell frame');
  remaining = remaining.slice(files.length);
  const body = new Uint8Array(bytes);
  let offset = 0;
  for (const chunk of chunks) { body.set(chunk, offset); offset += chunk.length; }
  return { status: 0, files, more: remaining.length > 0, body };
}

function dispatch(request) {
  if (request.kind === 'python_sync_failed')
    throw Error('Shell stopped after Python synchronization failure: ' + request.message);
  if (request.kind === 'python_delta') return deltaPage();
  if (request.kind === 'workspace') return checkpoint(request);
  if (request.kind === 'python') {
    if (!runId || pending) throw Error('Unexpected Python broker request');
    return new Promise(resolve => {
      const id = String(++nextRequest);
      pending = { id, resolve, kind: 'python' };
      send({ type: 'python_request', id, request: { ...request, body: request.has_stdin ? request.body : null } });
    });
  }
  if (request.kind !== 'http' || !runId || pending) throw Error('Unexpected shell broker request');
  return new Promise(resolve => {
    const id = String(++nextRequest);
    pending = { id, resolve, kind: 'http' };
    send({ type: 'http_request', id, request: { ...request, body: request.has_body ? request.body : null } });
  });
}

async function invoke(command) {
  const events = await shell(command);
  const failure = events.find(event => event.Diagnostic?.[0] === 'Error');
  if (failure) throw Error(failure.Diagnostic[1]);
  return events;
}

async function read(path) {
  const events = await invoke({ ReadFile: { path } });
  if (!events[0]?.Stdout) throw Error('Missing shell file bytes for ' + path);
  return new Uint8Array(events[0].Stdout);
}

async function boot({ bridge, wasm, files }) {
  let factory = typeof createShell === 'function' ? createShell : null;
  if (!factory) {
    const url = URL.createObjectURL(new Blob([bridge], { type: 'text/javascript' }));
    try {
      ({ createShell: factory } = await import(url));
    } finally { URL.revokeObjectURL(url); }
  }
  shell = await factory(wasm, dispatch, 100000);
  await invoke({ Directory: { path: '/workspace', create: true } });
  initial = new Map(files.map(row => [row.path, row]));
  for (const { path, kind, data } of files) {
    if (kind === 'directory') await invoke({ Directory: { path, create: true } });
    else {
      await invoke({ WriteFile: { path, data: Array.from(data) } });
      if (!equal(data, await read(path))) throw Error('Shell file restore mismatch for ' + path);
    }
  }
  send({ type: 'ready' });
}

function equal(a, b) {
  return a.length === b.length && a.every((byte, i) => byte === b[i]);
}

async function run(job) {
  runId = job.run_id;
  limits = job;
  const quoted = value => "'" + value.replaceAll("'", "'\\''") + "'";
  const setup = await invoke({ Run: { input: 'export WASMSH_DATE=' + quoted(job.clock) + ' && cd ' + quoted(job.cwd) } });
  if (!setup.some(event => event.Exit === 0)) throw Error('Cannot enter shell working directory ' + job.cwd);
  const events = await shell({ Run: { input: job.command } });
  let code, remaining = job.output_bytes;
  for (const event of events) {
    if (event.Exit !== undefined) code = event.Exit;
    const bytes = event.Stdout ?? event.Stderr ?? (event.Diagnostic && utf8.encode(event.Diagnostic[1] + '\n'));
    if (!bytes) continue;
    if (bytes.length > remaining) { send({ type: 'output_limit' }); return; }
    remaining -= bytes.length;
    send({ type: 'output', channel: event.Stdout ? 'stdout' : 'stderr', data: new Uint8Array(bytes) });
  }
  if (!Number.isInteger(code)) throw Error('Shell finished without an exit status');
  send({ type: 'exit', code });
}

self.onmessage = async ({ data }) => {
  try {
    if (data.type === 'boot' && !shell) await boot(data);
    else if (data.type === 'run' && shell && !runId) await run(data);
    else if (data.type === 'workspace_ack' && pending?.id === data.id) {
      const { resolve } = pending;
      pending = undefined;
      for (const row of batch) {
        if (row.remove) initial.delete(row.path);
        else initial.set(row.path, row);
      }
      batch = [];
      batchBytes = 0;
      resolve({ status: 0 });
    }
    else if (data.type === 'python_response' && pending?.id === data.id) {
      const { resolve } = pending;
      pending = undefined;
      remaining = data.changes ?? [];
      for (const row of remaining) {
        if (row.remove) initial.delete(row.path);
        else initial.set(row.path, { path: row.path, kind: row.kind, data: row.data });
      }
      resolve({
        status: data.status,
        error: data.error ?? '',
        stdout_len: data.stdout_len,
        more: remaining.length > 0,
        body: data.body ?? new Uint8Array(),
      });
    }
    else if (data.type === 'http_response' && pending?.id === data.id) {
      const { resolve } = pending;
      pending = undefined;
      resolve(data.error ? { status: 0, error: data.error } :
        { status: data.response.status, headers: data.response.headers, body: data.response.body ?? new Uint8Array() });
    }
  } catch (error) { send({ type: 'failed', message: error.message }); }
};
