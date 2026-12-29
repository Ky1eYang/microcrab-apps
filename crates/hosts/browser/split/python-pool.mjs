// Trusted supervisor-side pool for on-demand, prewarmed, single-use Python Workers.
// Keeps ZERO Python bytes loaded at shell startup and AT MOST ONE clean unused
// standby per scope after first use. Used Workers are always terminated and
// acknowledged before replenishment.
import { browserHttpFailure } from '../browser/network-diagnostics.mjs';

const decoder = new TextDecoder('utf-8', { fatal: true });
const MAX_REPLY_BODY = 1024 * 1024;
const MAX_REPLY_META = 128 * 1024;

export class PythonPool {
  constructor(installation, { backend, onStatus, openTcpSession, readPythonRepoConfig } = {}) {
    this.installation = installation;
    this.backend = backend;
    this.onStatus = onStatus;
    this.openTcpSession = openTcpSession;
    this.readPythonRepoConfig = readPythonRepoConfig;
    this.pythonFiles = null;
    this.standby = null;
    this.preparing = null;
    this.active = null;
    this.activeTcpSession = null;
    this.abortActive = null;
    this.closed = false;
    this.generation = 0;
    this.nextRun = 0;
  }

  state() {
    if (this.active) return 'running';
    if (this.standby) return 'standby';
    if (this.preparing) return 'loading';
    if (this.pythonFiles) return 'degraded';
    return 'cold';
  }

  emitStatus() {
    this.onStatus?.(this.state());
  }

  async ensureFiles(signal) {
    if (!this.pythonFiles) {
      this.pythonFiles = await this.installation.handle.python(signal);
    }
    return this.pythonFiles;
  }

  async spawnWorker(pyEnv, signal) {
    const files = await this.ensureFiles(signal);
    signal?.throwIfAborted();
    const workerSource = files.get('pyodide/python-worker.mjs');
    if (!workerSource) throw Error('Verified installation missing pyodide/python-worker.mjs');
    const light = this.installation.light;
    const realmURL = URL.createObjectURL(new Blob([light.get('light/realm.html')], { type: 'text/html' }));
    const frame = document.createElement('iframe');
    if ('credentialless' in frame) frame.credentialless = true;
    frame.sandbox.add('allow-scripts');
    frame.hidden = true;
    frame.referrerPolicy = 'no-referrer';
    frame.setAttribute('aria-hidden', 'true');
    const realm = new URL(realmURL);
    realm.hash = encodeURIComponent(JSON.stringify({ origins: null, backend: new URL(this.backend).origin }));
    frame.src = realm.href;

    const channel = new MessageChannel();
    const port = channel.port1;
    let termResolve = null;
    let termNonce = null;
    let terminating = null;
    let terminated = false;
    const httpControllers = new Map();

    const instance = {
      frame,
      port,
      generation: pyEnv.generation ?? 0,
      installationHash: this.installation.handle.hash,
      httpControllers,
      requests: new Set(),
      onMessage: null,
      terminate: () => {
        if (terminated) return Promise.resolve();
        if (terminating) return terminating;
        for (const c of httpControllers.values()) c.abort();
        httpControllers.clear();
        terminating = (async () => {
          termNonce = crypto.randomUUID();
          let timer;
          try {
            const ack = new Promise((resolve, reject) => {
              termResolve = resolve;
              timer = setTimeout(() => reject(Error('Python Worker cleanup acknowledgment timed out')), 5000);
            });
            port.postMessage({ type: 'terminate', nonce: termNonce });
            await ack;
          } finally {
            clearTimeout(timer);
            frame.remove();
            port.close();
            terminated = true;
            termResolve = null;
          }
        })();
        return terminating;
      },
    };

    const ready = new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(Error('Python Worker initialization timed out')), 60000);
      const cleanup = () => clearTimeout(timer);
      const onAbort = () => { cleanup(); reject(signal.reason ?? Error('Python initialization cancelled')); };
      signal?.addEventListener('abort', onAbort, { once: true });
      port.onmessage = ({ data }) => {
        if (data.type === 'terminated' && data.nonce === termNonce) {
          termResolve?.();
          return;
        }
        if (data.type === 'realm_ready') {
          port.postMessage({
            type: 'start',
            source: decoder.decode(workerSource),
            boot: { type: 'boot', files, pyEnv: { generation: pyEnv.generation, packages: pyEnv.packages }, generation: pyEnv.generation },
          });
          return;
        }
        if (data.type === 'ready') {
          cleanup();
          signal?.removeEventListener('abort', onAbort);
          resolve();
          return;
        }
        if (data.type === 'failed' && !instance.onMessage) {
          cleanup();
          signal?.removeEventListener('abort', onAbort);
          reject(Error(data.message ?? 'Python Worker initialization failed'));
          return;
        }
        instance.onMessage?.(data);
      };
    });
    port.start();
    frame.onload = () => frame.contentWindow.postMessage({ type: 'connect' }, '*', [channel.port2]);
    document.body.append(frame);
    try {
      await ready;
      if (this.closed) {
        await this.retire(instance);
        throw Error('Python pool is closed');
      }
      return instance;
    } catch (error) {
      await this.retire(instance);
      throw error;
    } finally {
      URL.revokeObjectURL(realmURL);
    }
  }

  async retire(worker) {
    try {
      await worker.terminate();
    } catch (error) {
      this.cleanupFailure = error;
      throw error;
    } finally {
      await Promise.allSettled([...worker.requests]);
    }
  }

  async acquireWorker(pyEnv, signal) {
    signal?.throwIfAborted();
    if (this.cleanupFailure) throw this.cleanupFailure;
    if (this.preparing) {
      // The standby belongs to the shared scope. A cancelled waiter must
      // leave it available for another explicit invocation.
      let abort;
      try {
        const cancelled = new Promise((_, reject) => {
          abort = () => reject(signal.reason);
          signal?.addEventListener('abort', abort, { once: true });
        });
        await Promise.race([this.preparing, cancelled]);
      } finally {
        signal?.removeEventListener('abort', abort);
      }
    }
    signal?.throwIfAborted();
    if (this.cleanupFailure) throw this.cleanupFailure;
    if (this.closed) throw Error('Python pool is closed');
    const worker = this.standby;
    if (worker) {
      this.standby = null;
      if (worker.generation === pyEnv.generation && worker.installationHash === this.installation.handle.hash)
        return worker;
      await this.retire(worker);
    }
    signal?.throwIfAborted();
    return this.spawnWorker(pyEnv, signal);
  }

  scheduleReplenish(workspace) {
    if (this.closed || this.standby || this.preparing || !this.pythonFiles) return;
    const epoch = ++this.generation;
    const controller = new AbortController();
    this.replenishAbort = controller;
    const promise = (async () => {
      try {
        const pyEnv = await workspace.pyEnv();
        if (this.closed || epoch !== this.generation || controller.signal.aborted) return null;
        const worker = await this.spawnWorker(pyEnv, controller.signal);
        if (this.closed || epoch !== this.generation || controller.signal.aborted) {
          await this.retire(worker);
          return null;
        }
        this.standby = worker;
        return worker;
      } catch {
        return null;
      } finally {
        if (this.preparing === promise) this.preparing = null;
        this.emitStatus();
      }
    })();
    this.preparing = promise;
  }

  async invoke(request, { workspace, network, signal }) {
    if (this.closed) throw Error('Python pool is closed');
    signal?.throwIfAborted();
    if (this.active) throw Error('Python Worker slot is already busy');
    const runId = ++this.nextRun;
    const pyEnv = await workspace.pyEnv();
    const files = await workspace.files();
    const worker = await this.acquireWorker(pyEnv, signal);
    if (this.closed) {
      await this.retire(worker);
      throw Error('Python pool is closed');
    }
    const tcpSession = this.openTcpSession?.(signal) ?? null;
    const pythonRepo = this.readPythonRepoConfig?.() ?? null;
    this.active = worker;
    this.activeTcpSession = tcpSession;
    let onAbort = null;
    let result;
    try {
      this.emitStatus();
      result = await new Promise((resolve, reject) => {
        onAbort = () => reject(signal.reason ?? Error('Python execution cancelled'));
        this.abortActive = () => {
          if (onAbort) signal?.removeEventListener('abort', onAbort);
          reject(Error('Python pool is closed'));
        };
        signal?.addEventListener('abort', onAbort, { once: true });
        if (signal?.aborted) { onAbort(); return; }
        let tcpInFlight = 0;
        worker.onMessage = data => {
          if (signal?.aborted || this.active !== worker) return;
          if (data.type === 'http_cancel') {
            worker.httpControllers.get(data.id)?.abort();
            return;
          }
          if (
            data.type === 'tcp_open' ||
            data.type === 'tcp_write' ||
            data.type === 'tcp_read' ||
            data.type === 'tcp_close' ||
            data.type === 'tcp_shutdown_write' ||
            data.type === 'tcp_peek'
          ) {
            if (typeof data.id !== 'string' || data.id.length > 128) {
              worker.port.postMessage({ type: 'tcp_response', id: data.id, ok: false, error: 'Invalid TCP request id' });
              return;
            }
            if (!tcpSession) {
              worker.port.postMessage({ type: 'tcp_response', id: data.id, ok: false, error: 'Wisp TCP is unavailable' });
              return;
            }
            if (tcpInFlight >= 64) {
              worker.port.postMessage({ type: 'tcp_response', id: data.id, ok: false, error: 'Python TCP capacity exceeded' });
              return;
            }
            tcpInFlight++;
            const task = (async () => {
              try {
                let payload = {};
                if (data.type === 'tcp_open') {
                  payload = await tcpSession.open(data.request ?? {});
                } else if (data.type === 'tcp_write') {
                  payload = await tcpSession.write(data.handle, data.data);
                } else if (data.type === 'tcp_read') {
                  payload = await tcpSession.read(data.handle, data.max_bytes, data.timeout_ms);
                } else if (data.type === 'tcp_close') {
                  await tcpSession.close(data.handle);
                } else if (data.type === 'tcp_shutdown_write') {
                  await tcpSession.shutdownWrite(data.handle);
                } else if (data.type === 'tcp_peek') {
                  payload = tcpSession.peekReadable(data.handle);
                }
                if (this.active !== worker || signal?.aborted) return;
                worker.port.postMessage({ type: 'tcp_response', id: data.id, ok: true, ...payload });
              } catch (error) {
                if (this.active !== worker || signal?.aborted) return;
                worker.port.postMessage({
                  type: 'tcp_response',
                  id: data.id,
                  ok: false,
                  code: error?.code,
                  error: String(error?.message ?? error),
                });
              }
            })().finally(() => {
              tcpInFlight--;
              worker.requests.delete(task);
            });
            worker.requests.add(task);
            return;
          }
          if (data.type === 'http_request') {
            if (worker.httpControllers.size >= 8 || typeof data.id !== 'string' || data.id.length > 128 || worker.httpControllers.has(data.id)) {
              worker.port.postMessage({ type: 'http_response', id: data.id, error: 'Python HTTP capacity exceeded' });
              return;
            }
            const controller = new AbortController();
            worker.httpControllers.set(data.id, controller);
            const task = network.fetch(data.request, controller.signal).then(response => {
              if (this.active !== worker || controller.signal.aborted) return;
              worker.port.postMessage({ type: 'http_response', id: data.id, response });
            }).catch(error => {
              if (this.active !== worker || controller.signal.aborted) return;
              const failure = browserHttpFailure(error, data.request, controller.signal);
              worker.port.postMessage({ type: 'http_response', id: data.id, error: failure.message });
            }).finally(() => {
              worker.httpControllers.delete(data.id);
              worker.requests.delete(task);
            });
            worker.requests.add(task);
            return;
          }
          if (data.type === 'python_done' && data.run_id === runId) {
            signal?.removeEventListener('abort', onAbort);
            resolve(data);
            return;
          }
          if (data.type === 'failed') {
            signal?.removeEventListener('abort', onAbort);
            reject(Error(data.message ?? 'Python execution failed'));
          }
        };
        worker.port.postMessage({
          type: 'run',
          run_id: runId,
          argv: request.argv,
          cwd: request.cwd,
          env: request.env,
          stdin: request.body ?? new Uint8Array(),
          files,
          pyEnv,
          wispActive: Boolean(tcpSession),
          pythonRepo,
        });
      });
    } finally {
      if (onAbort) signal?.removeEventListener('abort', onAbort);
      worker.onMessage = null;
      this.active = null;
      this.activeTcpSession = null;
      this.abortActive = null;
      // Abort all open Wisp TCP/TLS streams before awaiting worker.requests drain.
      const closingTcp = tcpSession?.closeAll();
      // NEVER reuse a used Python Worker: terminate and await cleanup ACK.
      try {
        await this.retire(worker);
      } finally {
        await closingTcp;
        this.emitStatus();
      }
    }

    signal?.throwIfAborted();
    if (!Number.isInteger(result.status) || !(result.stdout instanceof Uint8Array) ||
        result.stdout.length > MAX_REPLY_BODY || typeof result.stderr !== 'string' ||
        new TextEncoder().encode(JSON.stringify(result.stderr)).length > MAX_REPLY_META - 256 ||
        !Array.isArray(result.changes) || !Array.isArray(result.pyEnvUpdates))
      throw Error('Python result exceeds the shell reply bounds or is malformed');
    if (result.changes.length && result.pyEnvUpdates.length)
      throw Error('A package command cannot also publish workspace changes');
    if (result.changes.length) {
      await workspace.commitShell(result.changes);
    }
    if (result.pyEnvUpdates.length) {
      await workspace.commitPyEnv(result.pyEnvUpdates, pyEnv.generation);
      // Package generation changed: invalidate any older standby before replenishing.
      try {
        await workspace.invalidateStandbys();
      } catch (error) {
        throw Object.assign(Error('Python environment committed, standby cleanup failed: ' + error.message),
          { committed: true });
      }
    }
    if (!signal?.aborted) this.scheduleReplenish(workspace);

    // The shell Worker pages the committed file changes separately from stdout.
    const body = result.stdout ?? new Uint8Array();
    return { status: result.status, error: result.stderr ?? '', stdout_len: body.length,
      body, changes: result.changes ?? [] };
  }

  async invalidateStandby(reset = false) {
    if (this.cleanupFailure) throw this.cleanupFailure;
    this.generation++;
    this.replenishAbort?.abort();
    this.replenishAbort = null;
    if (this.preparing) {
      const pending = this.preparing;
      this.preparing = null;
      await pending;
      if (this.cleanupFailure) throw this.cleanupFailure;
    }
    if (this.standby) {
      const s = this.standby;
      this.standby = null;
      await this.retire(s);
    }
    if (reset) this.pythonFiles = null;
    this.emitStatus();
  }

  async close() {
    this.closed = true;
    await this.invalidateStandby();
    if (this.activeTcpSession) {
      const session = this.activeTcpSession;
      this.activeTcpSession = null;
      await session.closeAll();
    }
    const active = this.active;
    const abortActive = this.abortActive;
    this.abortActive = null;
    abortActive?.();
    if (active) {
      await this.retire(active);
      if (this.active === active) this.active = null;
    }
  }
}
