// Physical data is shared. The authority to observe an operation stays with
// the exact logical binding. All reads and garbage collection use one tab lane.
import { Workspace, MAX_FILE_BYTES, MAX_FILES, MAX_WORKSPACE_BYTES,
  complete, digest, fault, pathOf, request } from '../browser/workspace.mjs';
import { sameScope } from '../browser/receipts.mjs';

const owners = new Map();
const LOCK_PREFIX = 'microcrab.browser-host.shared:';
const TAKEOVER_CHANNEL = 'microcrab.browser-host.shared.v1';
const tabId = globalThis.crypto?.randomUUID?.() ?? String(Math.random());
const takeoverBusyWaiters = new Map();
let takeoverChannel = null;
function ensureTakeoverChannel() {
  if (takeoverChannel || typeof BroadcastChannel !== 'function') return takeoverChannel;
  try {
    takeoverChannel = new BroadcastChannel(TAKEOVER_CHANNEL);
    takeoverChannel.onmessage = ({ data }) => {
      if (!data || data.sender === tabId || typeof data.key !== 'string') return;
      if (data.type === 'takeover-busy') {
        if (data.target !== tabId) return;
        const waiters = takeoverBusyWaiters.get(data.key);
        if (!waiters) return;
        for (const notify of waiters) notify();
        return;
      }
      if (data.type !== 'takeover') return;
      const slot = owners.get(data.key);
      if (!slot) return;
      void slot.ready.then(owner => {
        if (owners.get(data.key) !== slot) return;
        if (owner.pending > 0 || owner.resetting || owner.shell || owner.activeRequests > 0) {
          try {
            takeoverChannel?.postMessage({
              type: 'takeover-busy',
              key: data.key,
              sender: tabId,
              target: data.sender,
            });
          } catch {}
          return;
        }
        owner.epoch++;
        owners.delete(data.key);
        return Promise.allSettled([...owner.pools.values()].map(pool => pool.close()))
          .finally(() => {
            try { owner.db.close(); } catch {}
            owner.release.resolve();
          });
      }).catch(() => {});
    };
  } catch {
    takeoverChannel = null;
  }
  return takeoverChannel;
}
const objectName = /^blob-[a-f0-9-]{36}$/;
const wheelName = /^pywhl-[a-f0-9-]{36}$/;
const sharedLibName = /^pylib-[a-f0-9-]{36}$/;
const isPyEnvObject = name => wheelName.test(name) || sharedLibName.test(name);
const MAX_PY_ENV_ENTRY_BYTES = 64 * 1024 * 1024;
const MAX_PY_ENV_BYTES = 256 * 1024 * 1024;
const MAX_PY_ENV_PACKAGES = 128;
const cancelled = signal => {
  if (signal?.aborted) throw signal.reason ?? fault('cancelled', 'Workspace operation cancelled');
};
function storageError(error) {
  if (error instanceof DOMException && error.name !== 'AbortError')
    return fault(error.name === 'QuotaExceededError' ? 'limit' : 'io',
      'Browser workspace ' + error.name + ': ' + error.message);
  return error;
}

function target(input) {
  const path = pathOf(input);
  if (path === '/workspace' || input.includes('\\'))
    throw fault('denied', 'Workspace mutation leaves its mount or replaces the root');
  return path;
}


const fallbackLocks = new Map();
async function requestFallbackLock(lockName, options, callback) {
  if (options?.ifAvailable && fallbackLocks.has(lockName)) {
    return callback(null);
  }
  const prev = fallbackLocks.get(lockName) ?? Promise.resolve();
  let release;
  const next = new Promise(resolve => { release = resolve; });
  const tail = prev.then(() => next);
  fallbackLocks.set(lockName, tail);
  await prev;
  try {
    return await callback({ name: lockName });
  } finally {
    release();
    if (fallbackLocks.get(lockName) === tail) fallbackLocks.delete(lockName);
  }
}

function createIdbBlobDir(db, key) {
  const blobRange = () => IDBKeyRange.bound([key, ''], [key, '\uffff']);
  const makeHandle = (name) => ({
    kind: 'file',
    async getFile() {
      const rec = await request(db.transaction('blobs').objectStore('blobs').get([key, name]));
      if (!rec) throw new DOMException('File not found: ' + name, 'NotFoundError');
      const bytes = rec.data instanceof Uint8Array ? rec.data : new Uint8Array(rec.data);
      return {
        size: bytes.byteLength,
        async arrayBuffer() {
          return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
        },
      };
    },
    async createWritable() {
      const chunks = [];
      let aborted = false;
      return {
        async write(data) {
          if (aborted) throw new Error('Writable stream aborted');
          const bytes = data instanceof Uint8Array
            ? data
            : data instanceof ArrayBuffer
              ? new Uint8Array(data)
              : ArrayBuffer.isView(data)
                ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
                : new Uint8Array(await new Blob([data]).arrayBuffer());
          chunks.push(bytes.slice());
        },
        async close() {
          if (aborted) return;
          const total = chunks.reduce((n, c) => n + c.byteLength, 0);
          const merged = new Uint8Array(total);
          let offset = 0;
          for (const c of chunks) { merged.set(c, offset); offset += c.byteLength; }
          const tx = db.transaction('blobs', 'readwrite');
          const done = complete(tx);
          tx.objectStore('blobs').put({ namespace: key, name, data: merged });
          await done;
        },
        async abort() { aborted = true; chunks.length = 0; },
      };
    },
  });
  return {
    async *entries() {
      const rows = await request(db.transaction('blobs').objectStore('blobs').getAll(blobRange()));
      for (const row of rows) yield [row.name, makeHandle(row.name)];
    },
    async getFileHandle(name, opts) {
      if (!opts?.create) {
        const rec = await request(db.transaction('blobs').objectStore('blobs').get([key, name]));
        if (!rec) throw new DOMException('File not found: ' + name, 'NotFoundError');
      }
      return makeHandle(name);
    },
    async removeEntry(name) {
      const tx = db.transaction('blobs', 'readwrite');
      const done = complete(tx);
      tx.objectStore('blobs').delete([key, name]);
      await done;
    },
  };
}

async function requestSharedLock(lockName, options) {
  const ready = Promise.withResolvers(), release = Promise.withResolvers();
  const requestLock = navigator.locks
    ? (name, opts, cb) => navigator.locks.request(name, opts, cb)
    : requestFallbackLock;
  const held = requestLock(lockName, options, lock => {
    if (!lock) {
      ready.reject(fault('conflict', 'sandbox_owned_by_another_tab'));
      return;
    }
    ready.resolve();
    return release.promise;
  });
  held.catch(ready.reject);
  await ready.promise;
  return { held, release };
}

async function acquire(key, forceTakeover = false) {
  ensureTakeoverChannel();
  const lockName = LOCK_PREFIX + key;
  let held, release;
  try {
    ({ held, release } = await requestSharedLock(lockName, { ifAvailable: true }));
  } catch (error) {
    if (!forceTakeover || error?.code !== 'conflict') throw error;
    const ac = new AbortController();
    let busy = false;
    let timedOut = false;
    const onBusy = () => {
      busy = true;
      ac.abort(fault('conflict', 'sandbox_owned_by_another_tab'));
    };
    let waiters = takeoverBusyWaiters.get(key);
    if (!waiters) {
      waiters = new Set();
      takeoverBusyWaiters.set(key, waiters);
    }
    waiters.add(onBusy);
    try { takeoverChannel?.postMessage({ type: 'takeover', key, sender: tabId }); } catch {}
    const timer = setTimeout(() => {
      timedOut = true;
      ac.abort();
    }, 600);
    try {
      ({ held, release } = await requestSharedLock(lockName, { signal: ac.signal }));
    } catch (waitError) {
      if (busy) throw fault('conflict', 'sandbox_owned_by_another_tab');
      if (!timedOut || waitError?.name !== 'AbortError') throw waitError;
      ({ held, release } = await requestSharedLock(lockName, { steal: true }));
    } finally {
      clearTimeout(timer);
      waiters.delete(onBusy);
      if (waiters.size === 0) takeoverBusyWaiters.delete(key);
    }
  }
  let db;
  try {
    const opening = indexedDB.open('microcrab.browser-host.shared.v1', 3);
    opening.onupgradeneeded = () => {
      const db = opening.result;
      if (!db.objectStoreNames.contains('files'))
        db.createObjectStore('files', { keyPath: ['namespace', 'path'] });
      if (!db.objectStoreNames.contains('meta'))
        db.createObjectStore('meta', { keyPath: 'namespace' });
      if (!db.objectStoreNames.contains('receipts'))
        db.createObjectStore('receipts', { keyPath: ['namespace', 'operation_id'] });
      if (!db.objectStoreNames.contains('pyenv'))
        db.createObjectStore('pyenv', { keyPath: ['namespace', 'name'] });
      if (!db.objectStoreNames.contains('blobs'))
        db.createObjectStore('blobs', { keyPath: ['namespace', 'name'] });
    };
    db = await request(opening);
    let dir;
    if (navigator.storage?.getDirectory) {
      const root = await navigator.storage.getDirectory();
      const parent = await root.getDirectoryHandle('microcrab-browser-host-v1', { create: true });
      dir = await parent.getDirectoryHandle(key, { create: true });
    } else {
      dir = createIdbBlobDir(db, key);
    }
    const owner = { key, db, dir, held, release, tail: Promise.resolve(), pending: 0, epoch: 0, pools: new Map() };
    await sweep(owner, await index(owner));
    const packages = await request(db.transaction('pyenv').objectStore('pyenv').getAll(range(key)));
    await sweepPyEnv(owner, packages);
    return owner;
  } catch (error) {
    db?.close();
    release.resolve();
    await held;
    throw storageError(error);
  }
}

function range(key) {
  return IDBKeyRange.bound([key, ''], [key, '\uffff']);
}

async function index(owner) {
  const tx = owner.db.transaction(['files','meta']);
  const [rows, state] = await Promise.all([
    request(tx.objectStore('files').getAll(range(owner.key), MAX_FILES + 1)),
    request(tx.objectStore('meta').get(owner.key)),
  ]);
  if (rows.length > MAX_FILES || rows.length !== (state?.count ?? 0) ||
      rows.reduce((sum, row) => sum + row.size, 0) !== (state?.bytes ?? 0))
    throw fault('io', 'Committed workspace index and quota counters disagree');
  return { rows, revision: state?.revision ?? 0 };
}

// Only files with our immutable object naming convention are eligible. The
// lock and serialized lane exclude other writers and all outstanding readers.
async function sweep(owner, snapshot) {
  const live = new Set(snapshot.rows.map(row => row.object));
  let reclaimed = 0;
  for await (const [name, handle] of owner.dir.entries()) {
    if (handle.kind === 'file' && objectName.test(name) && !live.has(name)) {
      reclaimed += (await handle.getFile()).size;
      await owner.dir.removeEntry(name);
    }
  }
  owner.reclaimedBytes = (owner.reclaimedBytes ?? 0) + reclaimed;
}

async function materialize(owner, row) {
  let data = new Uint8Array();
  if (row.kind === 'file') {
    if (!objectName.test(row.object)) throw fault('io', 'Malformed workspace object reference');
    const handle = await owner.dir.getFileHandle(row.object);
    const file = await handle.getFile();
    if (file.size !== row.size || file.size > MAX_FILE_BYTES)
      throw fault('io', 'Committed workspace object size mismatch for ' + row.path);
    data = new Uint8Array(await file.arrayBuffer());
  }
  if (await digest(data) !== row.version)
    throw fault('io', 'Committed workspace digest mismatch for ' + row.path);
  return { path: row.path, kind: row.kind, version: row.version, data };
}

async function stage(owner, data, signal) {
  const name = 'blob-' + crypto.randomUUID();
  const handle = await owner.dir.getFileHandle(name, { create: true });
  const stream = await handle.createWritable();
  try {
    await stream.write(data);
    cancelled(signal);
    await stream.close();
    return name;
  } catch (error) {
    await stream.abort().catch(() => {});
    throw error;
  }
}

async function publish(store, snapshot, updates, state, receipt, output, signal) {
  const { db, key } = store.owner;
  const tx = db.transaction(['files','meta','receipts'], 'readwrite');
  const done = complete(tx);
  try {
    const meta = tx.objectStore('meta'), files = tx.objectStore('files');
    const current = await request(meta.get(key));
    // Every pointer change increments this revision in the same transaction.
    // A changed base invalidates every precondition checked against the snapshot.
    if ((current?.revision ?? 0) !== snapshot.revision)
      throw fault('conflict', 'Workspace changed before publication');
    if (receipt) {
      const admitted = await request(tx.objectStore('receipts').get([store.namespace, receipt.operation_id]));
      if (admitted?.state.state !== 'intent')
        throw fault('operation_conflict', 'File publication requires an unconsumed durable intent');
      const ledger = await request(meta.get(store.namespace)) ?? { namespace: store.namespace };
      await store.ledger.stageReceipt(tx, ledger, { ...receipt, state: { state: 'completed', result: { Ok: output } } });
      meta.put(ledger);
    }
    cancelled(signal);
    for (const [path, row] of updates) {
      if (row) files.put(row);
      else files.delete([key, path]);
    }
    meta.put({ ...state, namespace: key, revision: snapshot.revision + 1 });
    await done;
    return output;
  } catch (error) {
    try { tx.abort(); } catch {}
    await done.catch(() => {});
    throw error;
  }
}

export class OpfsWorkspaceStore {
  static async open({ backend, owner, browserId, conversationId, workspaceId, scope, forceTakeover = false }) {
    if (!globalThis.indexedDB)
      throw fault('unsupported', 'Shared workspace requires IndexedDB');
    const identity = [backend, owner, browserId];
    const binding = [workspaceId, conversationId, scope?.backend_id, scope?.binding_id];
    if (![...identity, ...binding].every(v => typeof v === 'string' && v.length > 0) ||
        !sameScope(scope, scope) || scope.conversation_id !== conversationId)
      throw fault('denied', 'Missing or inconsistent workspace binding');
    const key = await digest(JSON.stringify(identity));
    const namespace = await digest(JSON.stringify([key, ...binding]));
    let slot = owners.get(key);
    if (!slot) {
      slot = { ready: acquire(key, forceTakeover), refs: 0 };
      owners.set(key, slot);
    }
    slot.refs++;
    try {
      const physical = await slot.ready;
      if (physical.resetting) throw fault('conflict', 'Workspace reset in progress');
      return new OpfsWorkspaceStore(physical, slot, namespace, scope);
    } catch (error) {
      if (!--slot.refs) owners.delete(key);
      throw error;
    }
  }

  constructor(owner, slot, namespace, scope) {
    this.owner = owner;
    this.epoch = owner.epoch;
    this.slot = slot;
    this.namespace = namespace;
    this.scope = Object.freeze({ ...scope });
    // Reuse the existing receipt quota, reservation and settlement checks.
    // The ledger never opens or reads the legacy per-conversation file store.
    this.ledger = new Workspace(owner.db, namespace);
  }

  enqueue(action) {
    if (this.closed) return Promise.reject(fault('denied', 'Workspace attachment closed'));
    if (this.epoch !== this.owner.epoch || this.owner.resetting)
      return Promise.reject(fault('conflict', 'Workspace attachment invalidated by reset'));
    this.owner.pending++;
    const pending = this.owner.tail.then(action).catch(error => { throw storageError(error); })
      .finally(() => { this.owner.pending--; });
    this.owner.tail = pending.catch(() => {});
    return pending;
  }

  // A validated new Host request can renew an idle attachment after a
  // committed reset. Keep references to the previous mount permanently stale.
  renew() {
    if (this.closed || this.owner.resetting || this.epoch === this.owner.epoch) return this;
    const fresh = new OpfsWorkspaceStore(this.owner, this.slot, this.namespace, this.scope);
    this.closed = true;
    return fresh;
  }

  pythonPool(hash, create) {
    const pools = this.owner.pools;
    if (!pools.has(hash)) pools.set(hash, create());
    return pools.get(hash);
  }

  async invalidateStandbys() {
    for (const pool of this.owner.pools.values()) await pool.invalidateStandby();
  }

  clearWorkspace(signal) { return this.reset(true, false, signal); }
  clearPyEnv(signal) { return this.reset(false, true, signal); }
  fullReset(signal) { return this.reset(true, true, signal); }

  async reset(files, python, signal) {
    const owner = this.owner;
    if (this.closed || this.epoch !== owner.epoch) throw fault('conflict', 'Stale workspace reset');
    if (owner.shell || owner.pending || owner.resetting || owner.activeRequests)
      throw fault('conflict', 'Shared workspace is busy');
    const pending = this.enqueue(async () => {
      cancelled(signal);
      for (const pool of owner.pools.values()) {
        if (pool.cleanupFailure) throw pool.cleanupFailure;
        if (python) await pool.invalidateStandby(true);
      }
      cancelled(signal);
      // One durable publication for both namespaces. The receipt ledger
      // and scope identity are independent of the cleared file ranges.
      const tx = owner.db.transaction(['files','pyenv','meta'], 'readwrite');
      const done = complete(tx);
      const outcome = {};
      try {
        const meta = tx.objectStore('meta');
        const pyKey = 'pyenv:' + owner.key;
        const [work, env] = await Promise.all([request(meta.get(owner.key)), request(meta.get(pyKey))]);
        cancelled(signal);
        if (files) {
          outcome.revision = (work?.revision ?? 0) + 1;
          tx.objectStore('files').delete(range(owner.key));
          meta.put({ namespace: owner.key, revision: outcome.revision, bytes: 0, count: 0 });
        }
        if (python) {
          outcome.generation = (env?.generation ?? 0) + 1;
          tx.objectStore('pyenv').delete(range(owner.key));
          meta.put({ namespace: pyKey, generation: outcome.generation, bytes: 0, count: 0 });
        }
        await done;
      } catch (error) {
        try { tx.abort(); } catch {}
        await done.catch(() => {});
        throw error;
      }
      if (files) owner.epoch++;
      try {
        if (files) await sweep(owner, { rows: [] });
        if (python) await sweepPyEnv(owner, []);
      } catch (error) {
        const scope = files ? (python ? 'Workspace and Python environment' : 'Workspace') : 'Python environment';
        throw fault('io', scope + ' cleared, object reclamation incomplete: ' + error.message);
      }
      return outcome;
    });
    owner.resetting = true;
    try { return await pending; } finally { owner.resetting = false; }
  }

  admit() {
    if (this.closed || this.owner.resetting || this.epoch !== this.owner.epoch)
      throw fault('conflict', 'Workspace attachment is no longer active');
    this.owner.activeRequests = (this.owner.activeRequests ?? 0) + 1;
    return () => { this.owner.activeRequests--; };
  }

  verify(receipt) {
    if (receipt && !sameScope(this.scope, receipt.scope))
      throw fault('operation_conflict', 'Workspace operation belongs to another binding');
  }
  receipt(id) { return this.enqueue(() => this.ledger.receipt(id)); }
  receipts() { return this.enqueue(() => this.ledger.receipts()); }
  record(value, reserve) {
    this.verify(value);
    return this.enqueue(() => this.ledger.record(value, reserve));
  }
  checkReceiptCapacity(count, bytes) {
    return this.enqueue(() => this.ledger.checkReceiptCapacity(count, bytes));
  }

  async file(input) {
    const path = target(input);
    return this.enqueue(async () => {
      const row = await request(this.owner.db.transaction('files').objectStore('files').get([this.owner.key, path]));
      if (row) return materialize(this.owner, row);
    });
  }
  files() {
    return this.enqueue(async () => {
      const rows = [];
      for (const row of (await index(this.owner)).rows) rows.push(await materialize(this.owner, row));
      return rows;
    });
  }

  beginShell() {
    return this.enqueue(async () => {
      for (const pool of this.owner.pools.values()) if (pool.cleanupFailure) throw pool.cleanupFailure;
      if (this.owner.shell) throw fault('conflict', 'Shared workspace has a running shell');
      const snapshot = await index(this.owner);
      const files = [];
      for (const row of snapshot.rows) files.push(await materialize(this.owner, row));
      this.owner.shell = this;
      this.base = snapshot.revision;
      return files;
    });
  }
  finishShell() {
    if (this.owner.shell === this) this.owner.shell = null;
  }
  commitShell(changes) {
    return this.commitMutation(changes, null, null, null, null, true);
  }

  async write(input, value, condition, kind = 'file', receipt = null, signal) {
    const path = target(input), data = new Uint8Array(value);
    return this.commitMutation([{ path, kind, data }], rows => {
      const old = rows.get(path);
      if (old && old.kind !== kind) throw fault('conflict', 'Workspace entry type changed');
      if (condition === 'missing' ? old : condition && (!old || condition.version !== old.version))
        throw fault('conflict', 'File version changed');
    }, updates => ({ bytes: data.length, version: updates.get(path).version }), receipt, signal);
  }

  listEntries() {
    return this.enqueue(async () => {
      const snapshot = await index(this.owner);
      const entries = snapshot.rows
        .map(row => ({ path: row.path, kind: row.kind, size: row.size, version: row.version }))
        .sort((a, b) => a.path.localeCompare(b.path));
      return { revision: snapshot.revision, entries };
    });
  }

  uploadFile(input, value) {
    const path = target(input), data = new Uint8Array(value);
    const parts = path.split('/').slice(2, -1);
    return this.commitMutation(snapshot => {
      const existing = new Map(snapshot.rows.map(row => [row.path, row]));
      const targetRow = existing.get(path);
      if (targetRow && targetRow.kind !== 'file')
        throw fault('conflict', 'Workspace entry type changed');
      const list = [];
      let current = '/workspace';
      for (const part of parts) {
        current += '/' + part;
        const ancestor = existing.get(current);
        if (!ancestor) list.push({ path: current, kind: 'directory', data: new Uint8Array() });
        else if (ancestor.kind !== 'directory')
          throw fault('conflict', 'Parent path is not a directory: ' + current);
      }
      list.push({ path, kind: 'file', data });
      return list;
    }, null, updates => ({ path, bytes: data.length, version: updates.get(path).version }));
  }

  removeEntry(input) {
    const path = target(input);
    return this.commitMutation(snapshot => {
      const entry = snapshot.rows.find(row => row.path === path);
      if (!entry) throw fault('not_found', 'Workspace entry not found');
      const list = [{ path, remove: true }];
      if (entry.kind === 'directory') {
        const prefix = path + '/';
        for (const row of snapshot.rows) {
          if (row.path.startsWith(prefix)) list.push({ path: row.path, remove: true });
        }
      }
      return list;
    }, null, null);
  }

  listPyEnv() {
    return this.enqueue(async () => {
      const owner = this.owner;
      const tx = owner.db.transaction(['pyenv', 'meta']);
      const pyMetaKey = 'pyenv:' + owner.key;
      const [rows, state] = await Promise.all([
        request(tx.objectStore('pyenv').getAll(range(owner.key), MAX_PY_ENV_PACKAGES + 1)),
        request(tx.objectStore('meta').get(pyMetaKey)),
      ]);
      checkPackageIndex(rows, state);
      const packages = rows
        .map(row => ({
          name: row.name,
          version: row.version,
          filename: row.filename,
          size: row.size,
          abi: row.abi,
          sha256: row.sha256,
          kind: row.kind ?? 'wheel',
        }))
        .sort((a, b) => a.name.localeCompare(b.name));
      return {
        generation: state?.generation ?? 0,
        bytes: state?.bytes ?? 0,
        count: state?.count ?? 0,
        packages,
      };
    });
  }

  commitMutation(changes, validate, output, receipt, signal, shell = false) {
    this.verify(receipt);
    return this.enqueue(async () => {
      cancelled(signal);
      const owner = this.owner;
      if (shell ? owner.shell !== this : owner.shell)
        throw fault('conflict', 'Workspace shell ownership changed or is busy');
      const snapshot = await index(owner);
      if (shell && this.base !== snapshot.revision) throw fault('conflict', 'Stale shell view');
      const list = typeof changes === 'function' ? changes(snapshot) : changes;
      if (!Array.isArray(list) || list.length > MAX_FILES * 2)
        throw fault('limit', 'Workspace change set exceeds its entry limit');
      if (shell && !list.length) return;
      const rows = new Map(snapshot.rows.map(row => [row.path, row]));
      const state = { bytes: snapshot.rows.reduce((n, row) => n + row.size, 0), count: rows.size };
      if (validate) {
        const sources = new Map(rows);
        for (const { path } of list) {
          const old = rows.get(path);
          if (old) sources.set(path, await materialize(owner, old));
        }
        validate(sources, state);
      }
      const updates = new Map();
      for (const change of list) {
        const path = target(change.path);
        if (path !== change.path || updates.has(path)) throw fault('denied', 'Aliased workspace change');
        const old = rows.get(path);
        if (old) { state.bytes -= old.size; state.count--; }
        let row = null;
        if (change.remove) {
          if (!old) throw fault('conflict', 'Removed workspace entry is missing');
          rows.delete(path);
        } else {
          const { data, kind } = change;
          if (!(data instanceof Uint8Array) || !['file','directory'].includes(kind) ||
              (kind === 'directory' && data.length)) throw fault('invalid_request', 'Malformed workspace entry');
          if (data.length > MAX_FILE_BYTES) throw fault('limit', 'Browser file exceeds its quota');
          row = { namespace: owner.key, path, kind, size: data.length, version: await digest(data) };
          rows.set(path, row);
          state.bytes += data.length;
          state.count++;
        }
        updates.set(path, row);
      }
      if (state.count > MAX_FILES || state.bytes > MAX_WORKSPACE_BYTES)
        throw fault('limit', 'Shared workspace quota exceeded');
      for (const path of rows.keys()) {
        const parent = path.slice(0, path.lastIndexOf('/'));
        if (parent !== '/workspace' && rows.get(parent)?.kind !== 'directory')
          throw fault('conflict', 'Missing workspace directory for ' + path);
      }
      const result = typeof output === 'function' ? output(updates) : output;
      await sweep(owner, snapshot);
      for (const change of list) {
        cancelled(signal);
        const row = updates.get(change.path);
        if (row?.kind === 'file') row.object = await stage(owner, change.data, signal);
      }
      cancelled(signal);
      await publish(this, snapshot, updates, state, receipt, result, signal);
      if (shell) this.base = snapshot.revision + 1;
      return result;
    });
  }

  async pyEnv() {
    return this.enqueue(async () => {
      const owner = this.owner;
      const tx = owner.db.transaction(['pyenv', 'meta']);
      const pyMetaKey = 'pyenv:' + owner.key;
      const [rows, state] = await Promise.all([
        request(tx.objectStore('pyenv').getAll(range(owner.key), MAX_PY_ENV_PACKAGES + 1)),
        request(tx.objectStore('meta').get(pyMetaKey)),
      ]);
      checkPackageIndex(rows, state);
      const packages = [];
      for (const row of rows) {
        const kind = row.kind ?? 'wheel';
        const validObj = kind === 'shared_library' ? sharedLibName.test(row.object) : wheelName.test(row.object);
        if (!validObj) throw fault('io', 'Malformed Python package reference');
        const handle = await owner.dir.getFileHandle(row.object);
        const file = await handle.getFile();
        if (file.size !== row.size || file.size > MAX_PY_ENV_ENTRY_BYTES)
          throw fault('io', 'Python package size mismatch for ' + row.filename);
        const data = new Uint8Array(await file.arrayBuffer());
        if (await digest(data) !== row.sha256)
          throw fault('io', 'Python package digest mismatch for ' + row.filename);
        packages.push({ ...row, kind, data });
      }
      return { generation: state?.generation ?? 0, packages };
    });
  }

  async commitPyEnv(updates, expectedGeneration) {
    return this.enqueue(async () => {
      const owner = this.owner;
      const pyMetaKey = 'pyenv:' + owner.key;
      const readTx = owner.db.transaction(['pyenv', 'meta']);
      const [existing, state] = await Promise.all([
        request(readTx.objectStore('pyenv').getAll(range(owner.key), MAX_PY_ENV_PACKAGES + 1)),
        request(readTx.objectStore('meta').get(pyMetaKey)),
      ]);
      checkPackageIndex(existing, state);
      const currentGen = state?.generation ?? 0;
      if (expectedGeneration !== undefined && currentGen !== expectedGeneration)
        throw fault('conflict', 'Python environment changed before package publication');
      const map = new Map(existing.map(row => [row.name, row]));
      const staged = new Map();
      if (updates.length > MAX_PY_ENV_PACKAGES) throw fault('limit', 'Python package count quota exceeded');
      for (const pkg of updates) {
        const kind = pkg.kind ?? 'wheel';
        if (!(pkg.data instanceof Uint8Array) || !pkg.data.length || pkg.data.length > MAX_PY_ENV_ENTRY_BYTES ||
            typeof pkg.filename !== 'string' || pkg.filename.length > 255 || staged.has(pkg.name))
          throw fault('invalid_request', 'Invalid or duplicate Python package');
        let entry;
        if (kind === 'shared_library') {
          if (!/^[a-zA-Z0-9_][a-zA-Z0-9_.+!-]*[.]zip$/.test(pkg.filename) ||
              typeof pkg.name !== 'string' || !pkg.name.length || pkg.name.length > 128 ||
              !/^[a-z0-9][a-z0-9._-]*$/.test(pkg.name) ||
              typeof pkg.version !== 'string' || !pkg.version.length || pkg.version.length > 64)
            throw fault('invalid_request', 'Invalid Python shared library metadata');
          entry = {
            namespace: owner.key, kind: 'shared_library', name: pkg.name, version: pkg.version, filename: pkg.filename,
            size: pkg.data.byteLength, abi: typeof pkg.abi === 'string' && pkg.abi.length ? pkg.abi : 'emscripten_4_0_9',
            object: 'pylib-' + crypto.randomUUID(),
          };
        } else if (kind === 'wheel') {
          if (!/^[a-zA-Z0-9_][a-zA-Z0-9_.+!-]*[.]whl$/.test(pkg.filename) ||
              pkg.filename.split('-')[0].toLowerCase().replace(/[-_.]+/g, '-') !== pkg.name ||
              pkg.filename.split('-')[1] !== pkg.version)
            throw fault('invalid_request', 'Invalid or duplicate Python wheel');
          entry = {
            namespace: owner.key, kind: 'wheel', name: pkg.name, version: pkg.version, filename: pkg.filename,
            size: pkg.data.byteLength, abi: pkg.filename.slice(0, -4).split('-').slice(2).join('-'),
            object: 'pywhl-' + crypto.randomUUID(),
          };
        } else {
          throw fault('invalid_request', 'Unsupported Python package kind: ' + kind);
        }
        // Opaque Workers may lack SubtleCrypto. Hash and verify the actual
        // staged object here, before publishing its pointer and generation.
        map.set(pkg.name, entry);
        staged.set(pkg.name, entry);
      }
      if (map.size > MAX_PY_ENV_PACKAGES) throw fault('limit', 'Python package count quota exceeded');
      const totalBytes = [...map.values()].reduce((n, row) => n + row.size, 0);
      if (totalBytes > MAX_PY_ENV_BYTES) throw fault('limit', 'Python environment byte quota exceeded');
      await sweepPyEnv(owner, existing);
      for (const pkg of updates) {
        const entry = staged.get(pkg.name);
        entry.sha256 = await digest(pkg.data);
        if (pkg.sha256 != null && pkg.sha256 !== entry.sha256)
          throw fault('io', 'Python package digest mismatch before publication');
        const handle = await owner.dir.getFileHandle(entry.object, { create: true });
        const stream = await handle.createWritable();
        try {
          await stream.write(pkg.data);
          await stream.close();
        } catch (error) {
          await stream.abort().catch(() => {});
          throw error;
        }
        const file = await handle.getFile();
        if (file.size !== entry.size || await digest(new Uint8Array(await file.arrayBuffer())) !== entry.sha256)
          throw fault('io', 'Staged Python package digest mismatch for ' + entry.filename);
      }
      const tx = owner.db.transaction(['pyenv', 'meta'], 'readwrite');
      const done = complete(tx);
      const curMeta = await request(tx.objectStore('meta').get(pyMetaKey));
      if ((curMeta?.generation ?? 0) !== currentGen) {
        tx.abort();
        await done.catch(() => {});
        throw fault('conflict', 'Python environment changed concurrently');
      }
      for (const entry of staged.values()) tx.objectStore('pyenv').put(entry);
      const nextGen = currentGen + 1;
      tx.objectStore('meta').put({ namespace: pyMetaKey, generation: nextGen, bytes: totalBytes, count: map.size });
      await done;
      try { await sweepPyEnv(owner, [...map.values()]); }
      catch (error) {
        throw Object.assign(fault('io', 'Python environment committed, reclamation incomplete: ' + error.message),
          { committed: true });
      }
      return { generation: nextGen, bytes: totalBytes, count: map.size };
    });
  }

  async stats() {
    return this.enqueue(async () => {
      const owner = this.owner;
      const pyMetaKey = 'pyenv:' + owner.key;
      const tx = owner.db.transaction(['files', 'meta', 'pyenv']);
      const [wsMeta, pyMeta] = await Promise.all([
        request(tx.objectStore('meta').get(owner.key)),
        request(tx.objectStore('meta').get(pyMetaKey)),
      ]);
      const estimate = navigator.storage?.estimate ? await navigator.storage.estimate() : null;
      const persisted = navigator.storage?.persisted ? await navigator.storage.persisted() : null;
      return {
        workspaceBytes: wsMeta?.bytes ?? 0,
        workspaceCount: wsMeta?.count ?? 0,
        workspaceRevision: wsMeta?.revision ?? 0,
        pyEnvBytes: pyMeta?.bytes ?? 0,
        pyEnvCount: pyMeta?.count ?? 0,
        pyEnvGeneration: pyMeta?.generation ?? 0,
        quota: estimate?.quota ?? null,
        usage: estimate?.usage ?? null,
        persisted,
      };
    });
  }

  // Export a consistent STORE-only ZIP of /workspace/ files, excluding /py-env/ and /meta/.
  async exportZip(signal) {
    return this.enqueue(async () => {
      cancelled(signal);
      const snapshot = await index(this.owner);
      const entries = [];
      for (const row of snapshot.rows) {
        cancelled(signal);
        if (row.kind !== 'file') continue;
        const file = await materialize(this.owner, row);
        const rel = file.path.replace(/^\/workspace\//, '');
        entries.push({ name: rel, data: file.data });
      }
      return buildStoreZip(entries);
    });
  }

  async close() {
    if (this.closed) return;
    this.closed = true;
    await this.owner.tail;
    this.finishShell();
    if (--this.slot.refs) return;
    owners.delete(this.owner.key);
    try {
      const results = await Promise.allSettled([...this.owner.pools.values()].map(pool => pool.close()));
      const failed = results.find(result => result.status === 'rejected');
      if (failed) throw failed.reason;
    } finally {
      this.owner.db.close();
      this.owner.release.resolve();
      await this.owner.held.catch(() => {});
    }
  }
}

function checkPackageIndex(rows, state) {
  const bytes = rows.reduce((sum, row) => sum + row.size, 0);
  if (rows.length > MAX_PY_ENV_PACKAGES || rows.length !== (state?.count ?? 0) ||
      bytes > MAX_PY_ENV_BYTES || bytes !== (state?.bytes ?? 0))
    throw fault('io', 'Committed Python package index and quota counters disagree');
}

async function sweepPyEnv(owner, liveRows) {
  const live = new Set(liveRows.map(row => row.object));
  for await (const [name, handle] of owner.dir.entries()) {
    if (handle.kind === 'file' && isPyEnvObject(name) && !live.has(name)) {
      await owner.dir.removeEntry(name);
    }
  }
}

// Pure JS STORE (method 0) ZIP builder with CRC-32; zero external dependencies.
const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[i] = c >>> 0;
  }
  return t;
})();
function crc32(bytes) {
  let c = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) c = CRC_TABLE[(c ^ bytes[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
function buildStoreZip(entries) {
  const enc = new TextEncoder();
  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const { name, data } of entries) {
    const nameBytes = enc.encode(name);
    const crc = crc32(data);
    const local = new Uint8Array(30 + nameBytes.length + data.length);
    const lv = new DataView(local.buffer);
    lv.setUint32(0, 0x04034b50, true);
    lv.setUint16(4, 20, true);
    lv.setUint16(6, 0x0800, true); // UTF-8
    lv.setUint16(8, 0, true); // STORE
    lv.setUint32(14, crc, true);
    lv.setUint32(18, data.length, true);
    lv.setUint32(22, data.length, true);
    lv.setUint16(26, nameBytes.length, true);
    local.set(nameBytes, 30);
    local.set(data, 30 + nameBytes.length);
    locals.push(local);

    const central = new Uint8Array(46 + nameBytes.length);
    const cv = new DataView(central.buffer);
    cv.setUint32(0, 0x02014b50, true);
    cv.setUint16(4, 20, true);
    cv.setUint16(6, 20, true);
    cv.setUint16(8, 0x0800, true);
    cv.setUint16(10, 0, true);
    cv.setUint32(16, crc, true);
    cv.setUint32(20, data.length, true);
    cv.setUint32(24, data.length, true);
    cv.setUint16(28, nameBytes.length, true);
    cv.setUint32(42, offset, true);
    central.set(nameBytes, 46);
    centrals.push(central);
    offset += local.length;
  }
  const centralSize = centrals.reduce((s, c) => s + c.length, 0);
  const end = new Uint8Array(22);
  const ev = new DataView(end.buffer);
  ev.setUint32(0, 0x06054b50, true);
  ev.setUint16(8, entries.length, true);
  ev.setUint16(10, entries.length, true);
  ev.setUint32(12, centralSize, true);
  ev.setUint32(16, offset, true);

  const out = new Uint8Array(offset + centralSize + end.length);
  let pos = 0;
  for (const part of locals) { out.set(part, pos); pos += part.length; }
  for (const part of centrals) { out.set(part, pos); pos += part.length; }
  out.set(end, pos);
  return out;
}
