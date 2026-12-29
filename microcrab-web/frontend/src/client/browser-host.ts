import { executeHttpFetch, isWispConfigured } from "./http-transport";
import { readPythonRepoConfig, type PythonRepoConfig } from "./python-repo-config";
import { createWispTcpSession, type WispTcpSession } from "./wisp-tcp";
import type { BrowserHostFlavor } from "./types";
import { diagnosticMessage, reportDiagnostic } from "./diagnostics";
import { t } from "../i18n";
import type { ApiClient } from "./api";

// Web Locks serialize callbacks, but a Firefox tab can still see an older
// localStorage snapshot. Allocate both IDs in one cross-tab IDB transaction.
export async function browserHostIdentity(
  backend: string,
  owner: string,
  conversationId: string,
) {
  const prefix = identityPrefix(backend, owner);
  const browser = localStorage.getItem(prefix + ":browser");
  const workspace = localStorage.getItem(prefix + ":" + conversationId);
  const db = await new Promise<IDBDatabase>((resolve, reject) => {
    const open = indexedDB.open("microcrab.browser-host.identity.v1", 1);
    open.onupgradeneeded = () => open.result.createObjectStore("ids");
    open.onsuccess = () => resolve(open.result);
    open.onerror = () => reject(open.error);
  });
  try {
    return await new Promise<{ browserId: string; workspaceId: string }>(
      (resolve, reject) => {
        const tx = db.transaction("ids", "readwrite");
        const ids = tx.objectStore("ids");
        function allocate(key: string[], seed: string | null) {
          const get = ids.get(key);
          const fresh = seed || crypto.randomUUID();
          get.onsuccess = () => {
            if (get.result === undefined) ids.add(fresh, key);
          };
          return () => get.result ?? fresh;
        }
        const browserId = allocate([backend, owner], browser);
        const workspaceId = allocate([backend, owner, conversationId], workspace);
        tx.oncomplete = () => resolve({ browserId: browserId(), workspaceId: workspaceId() });
        tx.onabort = () => reject(tx.error ?? Error("Browser identity allocation aborted"));
      },
    );
  } finally {
    db.close();
  }
}

function identityPrefix(backend: string, owner: string) {
  return `microcrab.browser-host.v1:${JSON.stringify([backend, owner])}`;
}

/** Bounded transport only: opaque payloads retain their exact route envelope.
 * Control may pass bulk chunks; each bulk producer awaits FIFO admission. */
export class BrowserHostTransport {
  private control: Item[] = [];
  private data: Item[] = [];
  private bytes = 0;
  private pumping = false;
  constructor(
    private socket: () => WebSocket | null,
    private sendText: (socket: WebSocket, text: string) => Promise<void>,
  ) {}
  send(frame: unknown): Promise<void> {
    const socket = this.socket();
    if (!socket || socket.readyState !== 1)
      return Promise.reject(Error("Browser Host route lost"));
    const text = JSON.stringify(frame);
    const bytes = new TextEncoder().encode(text).byteLength;
    if (
      bytes > 135168 ||
      this.control.length + this.data.length >= 64 ||
      this.bytes + bytes > 4194304
    )
      return Promise.reject(
        Error("Browser Host transport queue limit reached"),
      );
    return new Promise((resolve, reject) => {
      // This transport hint changes only scheduling, never execution authority.
      const bulk =
        (frame as { frame?: { kind?: string } })?.frame?.kind ===
        "transfer_chunk";
      (bulk ? this.data : this.control).push({
        socket,
        text,
        bytes,
        resolve,
        reject,
        deadline: Date.now() + 30000,
      });
      this.bytes += bytes;
      void this.pump();
    });
  }
  private async pump() {
    if (this.pumping) return;
    this.pumping = true;
    try {
      while (this.control.length || this.data.length) {
        const lane = this.control.length ? this.control : this.data;
        const item = lane[0];
        if (this.socket() !== item.socket || item.socket.readyState !== 1)
          throw Error("Browser Host route lost");
        if (Date.now() >= item.deadline)
          throw Error("Browser Host transport queue deadline exceeded");
        if (item.socket.bufferedAmount + item.bytes > 4194304) {
          await new Promise((resolve) => setTimeout(resolve, 10));
          continue;
        }
        await this.sendText(item.socket, item.text);
        lane.shift();
        this.bytes -= item.bytes;
        item.resolve();
      }
    } catch (error) {
      if (this.socket()?.readyState === 1)
        reportDiagnostic("browser_host", "transport", error);
      for (const item of [...this.control.splice(0), ...this.data.splice(0)])
        item.reject(error);
      this.bytes = 0;
    } finally {
      this.pumping = false;
    }
  }
}
interface Item {
  socket: WebSocket;
  text: string;
  bytes: number;
  deadline: number;
  resolve: () => void;
  reject: (reason: unknown) => void;
}

export interface ConversationScope {
  scope_version: 3;
  scope_kind: "conversation";
  binding_id: string;
  backend_id: string;
  conversation_id: string;
}
export interface BrowserSandboxOptions {
  transport: typeof executeHttpFetch;
  isWisp?: () => boolean;
  openTcpSession?: (signal?: AbortSignal) => WispTcpSession | null;
  readPythonRepoConfig?: () => PythonRepoConfig;
  backend: string;
  owner: string;
  browserId: string;
  workspaceId: string;
  conversationId: string;
  scope: ConversationScope;
  forceTakeover?: boolean;
  onFrame(frame: unknown): void;
}

export interface BrowserRuntime {
  activate?(): Promise<void>;
  lease: string;
  descriptor(): Promise<Record<string, unknown>>;
  handle(
    frame: unknown,
    scope: ConversationScope,
    send: (value: unknown) => Promise<void>,
  ): Promise<void>;
  close(): Promise<void>;
}
interface BrowserConnection {
  host: BrowserRuntime | null;
  serverOwned?: boolean;
  participant?: boolean;
  scope: ConversationScope;
  generation: string | null;
  flavor: BrowserHostFlavor;
}

export class BrowserConversations {
  private hosts = new Map<string, BrowserConnection>();
  private connecting = new Map<
    string,
    ReturnType<BrowserConversations["open"]>
  >();
  private epoch = 0;
  private flavors = new Map<
    string,
    { owner: string; flavor: BrowserHostFlavor }
  >();
  private revisions = new Map<string, number>();
  constructor(
    private api: ApiClient,
    private send: (frame: unknown) => Promise<void>,
    private prepareSandbox?: (options: BrowserSandboxOptions) => Promise<BrowserRuntime>,
  ) {}
  async connect(
    conversationId: string,
    owner: string,
    flavor: BrowserHostFlavor,
    forceTakeover = false,
    reconnect = false,
  ) {
    const pinned = this.flavors.get(conversationId);
    if (pinned && (pinned.owner !== owner || pinned.flavor !== flavor))
      throw Error(t("browserHost.bindingChanged"));
    this.flavors.set(conversationId, { owner, flavor });
    const current = this.hosts.get(conversationId);
    if (
      !forceTakeover &&
      !reconnect &&
      (current?.generation || current?.serverOwned || current?.participant)
    )
      return current;
    if (forceTakeover && current) await this.disconnect(conversationId, false);
    else if (reconnect && current) await this.disconnect(conversationId, true);
    const inFlight = this.connecting.get(conversationId);
    if (inFlight) return inFlight;
    const pending = this.open(
      conversationId,
      owner,
      flavor,
      this.epoch,
      this.revisions.get(conversationId) ?? 0,
      forceTakeover,
    );
    this.connecting.set(conversationId, pending);
    try {
      return await pending;
    } catch (error) {
      if (this.connecting.get(conversationId) === pending)
        reportDiagnostic("browser_host", "connect", error);
      throw error;
    } finally {
      if (this.connecting.get(conversationId) === pending)
        this.connecting.delete(conversationId);
    }
  }
  private async open(
    conversationId: string,
    owner: string,
    flavor: BrowserHostFlavor,
    epoch: number,
    revision: number,
    forceTakeover: boolean,
  ): Promise<BrowserConnection> {
    const current = () =>
      epoch === this.epoch &&
      revision === (this.revisions.get(conversationId) ?? 0);
    if (!owner) throw Error(t("browserHost.authenticationRequired"));
    let browserId: string, workspaceId: string;
    try {
      ({ browserId, workspaceId } = await browserHostIdentity(
        this.api.base,
        owner,
        conversationId,
      ));
    } catch (error) {
      const failure = Error(
        `${t("browserHost.storageUnavailable")} ${diagnosticMessage(error)}`,
      );
      reportDiagnostic(
        "storage",
        "browserHostIdentity",
        failure,
        undefined,
        "warn",
      );
      throw failure;
    }
    if (!current()) throw Error(t("browserHost.bindingChanged"));
    const binding = await this.api.command<
      ConversationScope & {
        host_flavor: BrowserHostFlavor;
        server_owned?: boolean;
      }
    >("conversation.binding", {
      conversation_id: conversationId,
      browser_id: browserId,
      workspace_id: workspaceId,
      host_flavor: flavor,
    });
    const { host_flavor, server_owned, ...scope } = binding;
    if (!current() || host_flavor !== flavor)
      throw Error(t("browserHost.bindingChanged"));
    if (
      scope.scope_version !== 3 ||
      scope.scope_kind !== "conversation" ||
      scope.conversation_id !== conversationId
    )
      throw Error(t("browserHost.bindingChanged"));
    if (server_owned === true) throw Error(t("browserHost.bindingChanged"));
    let frameOwner: BrowserConnection | undefined;
    const options = {
      backend: this.api.base,
      owner,
      browserId,
      workspaceId,
      conversationId,
      scope,
      forceTakeover,
      onFrame: (frame: unknown) => {
        const owner = frameOwner;
        if (!owner || !current() || this.hosts.get(conversationId) !== owner)
          return;
        void this.emit(conversationId, owner, frame).catch(
          (error: unknown) => {
            if (this.hosts.get(conversationId) === owner) {
              reportDiagnostic("browser_host", "emit", error);
              void this.disconnect(conversationId, false);
            }
          },
        );
      },
    };
    const prepare =
      this.prepareSandbox ??
      (async (opts: BrowserSandboxOptions) => {
        const { prepareBrowserHost } = await import(
          "../../../../crates/hosts/browser/split/start.mjs"
        );
        return prepareBrowserHost({
          ...opts,
          manifestUrl: new URL("/browser-host/split/current.json", location.origin).href,
        }) as Promise<BrowserRuntime>;
      });
    const host = await prepare({
      ...options,
      transport: executeHttpFetch,
      isWisp: isWispConfigured,
      openTcpSession: createWispTcpSession,
      readPythonRepoConfig,
    });
    if (!current()) {
      await host.close();
      throw Error(t("browserHost.bindingChanged"));
    }
    const connection = {
      host,
      scope,
      flavor,
      generation: null as string | null,
    };
    frameOwner = connection;
    this.hosts.set(conversationId, connection);
    try {
      const descriptor = await host.descriptor();
      // Descriptor hashing and attachment cross lifecycle boundaries. Closing or
      // replacing this exact host revokes its authority even if a new socket is ready.
      if (!current() || this.hosts.get(conversationId) !== connection)
        throw Error(t("browserHost.bindingChanged"));
      const attached = await this.api.command<{
        scope: ConversationScope;
        connection_generation?: string;
        attached?: boolean;
        server_owned?: boolean;
        ready: boolean;
        host_flavor: BrowserHostFlavor;
        reconciliation_error?: { code?: string; message?: string } | null;
      }>("conversation.attach", {
        conversation_id: conversationId,
        descriptor,
        lease_generation: host.lease,
        host_flavor: flavor,
        force_takeover: forceTakeover,
      });
      if (
        !current() ||
        this.hosts.get(conversationId) !== connection ||
        attached.host_flavor !== flavor ||
        attached.scope.binding_id !== scope.binding_id ||
        attached.scope.backend_id !== scope.backend_id ||
        attached.scope.conversation_id !== scope.conversation_id ||
        attached.scope.scope_kind !== scope.scope_kind ||
        attached.scope.scope_version !== scope.scope_version
      )
        throw Error(t("browserHost.bindingChanged"));
      if (!attached.ready) {
        if (attached.attached !== false && attached.reconciliation_error?.message)
          throw Error(attached.reconciliation_error.message);
        throw Error(t("browserHost.bindingChanged"));
      }
      if (attached.attached === false) {
        await host.close();
        if (!current() || this.hosts.get(conversationId) !== connection)
          throw Error(t("browserHost.bindingChanged"));
        const participant: BrowserConnection = {
          host: null,
          scope,
          flavor,
          generation: null,
          serverOwned: attached.server_owned === true,
          participant: attached.server_owned !== true,
        };
        this.hosts.set(conversationId, participant);
        return participant;
      }
      if (!attached.connection_generation)
        throw Error(t("browserHost.bindingChanged"));
      if (host.activate) {
        try {
          await host.activate();
        } catch (error) {
          if (current() && this.hosts.get(conversationId) === connection)
            await this.api
              .command("conversation.detach", { conversation_id: conversationId })
              .catch((cause: unknown) => reportDiagnostic("browser_host", "detach", cause));
          throw error;
        }
        if (!current() || this.hosts.get(conversationId) !== connection)
          throw Error(t("browserHost.bindingChanged"));
      }
      connection.generation = attached.connection_generation;
      return connection;
    } catch (error) {
      if (this.hosts.get(conversationId) === connection)
        this.hosts.delete(conversationId);
      await host.close();
      throw error;
    }
  }
  private async emit(
    id: string,
    connection: BrowserConnection,
    frame: unknown,
    generation = connection.generation,
  ) {
    if (this.hosts.get(id) !== connection || !generation) return;
    await this.send({
      lane: "conversation_host",
      conversation_id: id,
      connection_generation: generation,
      frame,
    });
  }
  receive(value: {
    conversation_id: string;
    connection_generation: string;
    frame: unknown;
  }) {
    const connection = this.hosts.get(value.conversation_id);
    if (!connection?.host || !value.connection_generation) return;
    // The Server may request recovery, status and process inventory before
    // replying to conversation.attach. Only the exact fresh lease may answer
    // those read-only reconciliation frames; no effect is admitted here.
    if (connection.generation === null && connection.host.activate) {
      const frame = value.frame as {
        lease_generation?: string;
        kind?: string;
        method?: { method?: string };
      };
      if (frame?.lease_generation !== connection.host.lease ||
          !(frame.kind === "ping" ||
            frame.kind === "status" ||
            (frame.kind === "request" &&
              (frame.method?.method === "recovery" ||
                frame.method?.method === "process_inventory"))))
        return;
    } else if (connection.generation !== value.connection_generation) return;
    // The authenticated Server envelope owns routing. Preserve its exact token
    // on the reply instead of rebinding old work to a later generation.
    void connection.host
      .handle(value.frame, connection.scope, (frame) =>
        this.emit(
          value.conversation_id,
          connection,
          frame,
          value.connection_generation,
        ),
      )
      .catch((error: unknown) => {
        if (this.hosts.get(value.conversation_id) === connection) {
          reportDiagnostic("browser_host", "handle", error);
          void this.disconnect(value.conversation_id, false);
        }
      });
  }
  async disconnect(id: string, detach = true) {
    this.revisions.set(id, (this.revisions.get(id) ?? 0) + 1);
    this.connecting.delete(id);
    const connection = this.hosts.get(id);
    this.hosts.delete(id);
    if (!connection) return;
    if (detach && connection.host)
      await this.api
        .command("conversation.detach", { conversation_id: id })
        .catch(() => {});
    await connection.host?.close();
  }
  async close() {
    this.epoch++;
    this.connecting.clear();
    this.flavors.clear();
    await Promise.all(
      [...this.hosts.keys()].map((id) => this.disconnect(id, false)),
    );
  }
  async invalidateAllPython() {
    await Promise.all(
      [...this.hosts.values()].map((conn) =>
        (conn.host as (BrowserRuntime & { invalidatePython?(): Promise<void> }) | null)?.invalidatePython?.() ?? Promise.resolve(),
      ),
    );
  }
  hasActiveConversation(): boolean {
    return [...this.hosts.values()].some((conn) => !!conn.host);
  }
}

export interface BrowserSandboxStats {
  workspaceBytes: number;
  workspaceCount: number;
  workspaceRevision: number;
  pyEnvBytes: number;
  pyEnvCount: number;
  pyEnvGeneration: number;
  quota: number | null;
  usage: number | null;
  persisted: boolean | null;
}

async function openSharedScope(backend: string, owner: string) {
  if (!owner) throw Error(t("browserHost.authenticationRequired"));
  const { browserId } = await browserHostIdentity(backend, owner, "settings");
  const { OpfsWorkspaceStore } = await import(
    "../../../../crates/hosts/browser/split/opfs.mjs"
  );
  const scopeId = "00000000-0000-0000-0000-000000000000";
  return OpfsWorkspaceStore.open({
    backend,
    owner,
    browserId,
    workspaceId: scopeId,
    conversationId: scopeId,
    scope: {
      scope_version: 3,
      scope_kind: "conversation",
      backend_id: backend,
      binding_id: scopeId,
      conversation_id: scopeId,
    },
  });
}

export async function readBrowserSandboxStats(
  backend: string,
  owner: string,
): Promise<BrowserSandboxStats> {
  const store = await openSharedScope(backend, owner);
  try {
    return await store.stats();
  } finally {
    await store.close();
  }
}

export async function exportBrowserWorkspaceZip(
  backend: string,
  owner: string,
): Promise<Uint8Array> {
  const store = await openSharedScope(backend, owner);
  try {
    return await store.exportZip();
  } finally {
    await store.close();
  }
}

export interface BrowserWorkspaceEntry {
  path: string;
  kind: "file" | "directory";
  size: number;
  version: string;
}

export interface BrowserPyEnvPackage {
  name: string;
  version: string;
  filename: string;
  size: number;
  abi: string;
  sha256: string;
  kind?: "wheel" | "shared_library";
}

export interface BrowserPyEnvListing {
  generation: number;
  bytes: number;
  count: number;
  packages: BrowserPyEnvPackage[];
}

export async function listBrowserWorkspaceEntries(
  backend: string,
  owner: string,
): Promise<{ revision: number; entries: BrowserWorkspaceEntry[] }> {
  const store = await openSharedScope(backend, owner);
  try {
    return await store.listEntries();
  } finally {
    await store.close();
  }
}

export async function readBrowserWorkspaceFile(
  backend: string,
  owner: string,
  path: string,
): Promise<{ path: string; kind: string; data: Uint8Array; version: string } | null> {
  const store = await openSharedScope(backend, owner);
  try {
    return (await store.file(path)) ?? null;
  } finally {
    await store.close();
  }
}

export async function uploadBrowserWorkspaceFile(
  backend: string,
  owner: string,
  path: string,
  data: Uint8Array,
): Promise<{ path: string; bytes: number; version: string }> {
  const store = await openSharedScope(backend, owner);
  try {
    return await store.uploadFile(path, data);
  } finally {
    await store.close();
  }
}

export async function deleteBrowserWorkspaceEntry(
  backend: string,
  owner: string,
  path: string,
): Promise<void> {
  const store = await openSharedScope(backend, owner);
  try {
    await store.removeEntry(path);
  } finally {
    await store.close();
  }
}

export async function listBrowserPyEnv(
  backend: string,
  owner: string,
): Promise<BrowserPyEnvListing> {
  const store = await openSharedScope(backend, owner);
  try {
    return await store.listPyEnv();
  } finally {
    await store.close();
  }
}

export async function runBrowserSandboxCleanup(
  backend: string,
  owner: string,
  action: "workspace" | "python" | "full",
): Promise<void> {
  const store = await openSharedScope(backend, owner);
  try {
    if (action === "workspace") await store.clearWorkspace();
    else if (action === "python") await store.clearPyEnv();
    else await store.fullReset();
  } finally {
    await store.close();
  }
}
