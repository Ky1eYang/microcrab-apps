import { reportDiagnostic } from "../diagnostics";
import { CommandError } from "../errors";
import type {
  HostConnectionState,
  HostDescriptor,
  SshConfigCatalog,
  SshConnectParams,
  SshManagedKeypair,
  SshOwnerKeyMeta,
  SshOwnerProfile,
  SshSaveVaultProfileRequest,
} from "../host";
import { hostCarrier } from "../host-locators";
import {
  outboundSignalUrl,
  signalOutbound,
  type OutboundOffer,
} from "../host-outbound";
import type { NativeHostState, NativeHostStateDetails } from "../types";
import { t } from "../../i18n";
import {
  relayReleaseWitness,
  type HostAttachResult,
  type HostLifecycleTrigger,
  type HostRelayRelease,
  type HttpCall,
} from "./routes";

export interface HostTransportDeps {
  url: (path: string) => string;
  http: HttpCall;
  command: <T>(
    method: string,
    params?: Record<string, unknown>,
  ) => Promise<T>;
  getSocket: () => WebSocket | null;
}

/** Manages project host observation, carrier attachment (gRPC/outbound/relay), and relay binary forwarding. */
export class HostTransportController {
  private projectHostWatch?: {
    projectId: string;
    id: string;
    sequence: number;
    update: (summary: NativeHostState | undefined) => void;
  };
  private hostProject: string | null = null;
  private outboundSupported = false;
  private hostTransport: "grpc" | "relay" | "outbound" | "ssh" | null = null;
  private hostDescriptor: HostDescriptor | null = null;
  private hostRelayRelease: HostRelayRelease | null = null;
  private hostGeneration: string | null = null;
  private hostEpoch = 0;
  private relayRelease: Promise<unknown> = Promise.resolve();
  private relaySocket: WebSocket | null = null;
  private relayForward: ((bytes: ArrayBuffer) => void) | null = null;

  constructor(private readonly deps: HostTransportDeps) {}

  setOutboundSupported(supported: boolean) {
    this.outboundSupported = supported;
  }

  forwardRelayBytes(bytes: ArrayBuffer) {
    if (bytes.byteLength <= 131072) this.relayForward?.(bytes);
  }

  handleProjectHostEvent(frame: {
    project_id?: unknown;
    subscription_id?: unknown;
    sequence?: unknown;
    summary?: { project_id?: unknown };
  }) {
    const watch = this.projectHostWatch;
    if (
      !watch ||
      frame.project_id !== watch.projectId ||
      frame.subscription_id !== watch.id
    )
      return;
    if (
      frame.sequence !== watch.sequence + 1 ||
      frame.summary?.project_id !== watch.projectId
    ) {
      this.stopProjectHostWatch();
      watch.update(undefined);
    } else {
      watch.sequence = frame.sequence as number;
      watch.update(frame.summary as NativeHostState);
    }
  }

  handleSocketClosed() {
    this.projectHostWatch = undefined;
    if (this.hostTransport === "relay" || this.relaySocket) this.hostEpoch++;
    this.closeRelay();
  }

  stop() {
    ++this.hostEpoch;
    this.hostProject = null;
    this.hostTransport = null;
    this.hostDescriptor = null;
    this.hostGeneration = null;
    this.closeRelay();
    this.projectHostWatch = undefined;
  }

  stopProjectHostWatch() {
    const watch = this.projectHostWatch;
    this.projectHostWatch = undefined;
    const socket = this.deps.getSocket();
    if (watch && socket?.readyState === WebSocket.OPEN)
      void this.deps
        .command("project.host_unwatch", { subscription_id: watch.id })
        .catch(() => {});
  }

  watchProjectHost(
    projectId: string,
    update: (summary: NativeHostState | undefined) => void,
  ) {
    const watch = { projectId, id: crypto.randomUUID(), sequence: -1, update };
    this.projectHostWatch = watch;
    void this.deps
      .command<{
        subscription_id: string;
        sequence: number;
        summary: NativeHostState;
      }>("project.host_watch", {
        project_id: projectId,
        subscription_id: watch.id,
      })
      .then((result) => {
        if (this.projectHostWatch !== watch) return;
        if (
          result?.subscription_id !== watch.id ||
          result.sequence !== 0 ||
          result.summary?.project_id !== projectId
        )
          throw Error("Invalid Project Host watch baseline");
        watch.sequence = 0;
        update(result.summary);
      })
      .catch(() => {
        if (this.projectHostWatch === watch) {
          this.stopProjectHostWatch();
          update(undefined);
        }
      });
  }

  currentHostProject() {
    return this.hostProject;
  }

  currentHostTransport() {
    return this.hostTransport;
  }

  ownsHostGeneration(
    projectId: string,
    generation: string | null | undefined,
  ) {
    return (
      !!generation &&
      this.hostProject === projectId &&
      this.hostGeneration === generation
    );
  }

  hasOpenRelayFor(projectId: string, generation?: string | null) {
    const socket = this.deps.getSocket();
    return (
      this.hostProject === projectId &&
      this.hostTransport === "relay" &&
      (generation === undefined ||
        this.ownsHostGeneration(projectId, generation)) &&
      socket?.readyState === WebSocket.OPEN &&
      this.relaySocket?.readyState === WebSocket.OPEN
    );
  }

  /** Releasing browser observation must never revoke a server-owned gRPC route. */
  async releaseHostObservation(trigger: HostLifecycleTrigger) {
    if (this.hostTransport === "relay") {
      await this.disconnectHost(false, { trigger, relayOnly: true });
      return;
    }
    ++this.hostEpoch;
    this.closeRelay();
    this.hostProject = null;
    this.hostTransport = null;
    this.hostDescriptor = null;
    this.hostGeneration = null;
  }

  private closeRelay() {
    const bridge = this.relaySocket;
    this.relaySocket = null;
    this.relayForward = null;
    this.hostRelayRelease = null;
    if (bridge && bridge.readyState < WebSocket.CLOSING) bridge.close();
  }

  /** Implicit browser cleanup has authority over only its authenticated relay.
   * Missing witnesses never fall back to a project-wide disconnect. */
  private releaseOwnedRelay(
    project: string,
    relay: HostRelayRelease | null,
    trigger: HostLifecycleTrigger,
  ) {
    if (!relay) return Promise.resolve();
    const release = this.deps.http(
      this.deps.url(
        `api/v1/projects/${encodeURIComponent(project)}/host/disconnect`,
      ),
      "POST",
      JSON.stringify({ revoke: false, relay_release: relay }),
      60000,
      "application/json",
      undefined,
      trigger,
    );
    this.relayRelease = release.catch(() => {});
    return release;
  }

  async connectHost(
    projectId: string,
    bridgeUrl: string,
    pairingToken: string | undefined,
    onState: (
      state: HostConnectionState,
      reason?: string,
      details?: NativeHostStateDetails,
    ) => void,
    options: {
      directory?: string;
      expectedHostId?: string;
      expectedWorkspaceId?: string;
      onlyIfUnattached?: boolean;
      trigger?: HostLifecycleTrigger;
      ssh?: SshConnectParams;
    } = {},
  ): Promise<HostDescriptor> {
    if (
      this.hasOpenRelayFor(projectId) &&
      !pairingToken &&
      this.hostDescriptor
    ) {
      onState("ready", undefined, {
        connection_generation: this.hostGeneration,
      });
      return this.hostDescriptor;
    }
    const epoch = ++this.hostEpoch;
    const previousRelayProject =
      this.hostTransport === "relay" ? this.hostProject : null;
    const previousRelayRelease = this.hostRelayRelease;
    this.closeRelay();
    // gRPC and ProxySSH stay server-dialed. WebSocket is a byte relay on this page's sockets.
    onState("connecting");
    let acquiredRelay: HostRelayRelease | null = null;
    try {
      const carrier = options.ssh ? "ssh" : hostCarrier(bridgeUrl);
      if (!carrier)
        throw new CommandError("invalid_request", t("hostDlg.badAddress"));
      await this.relayRelease;
      if (epoch !== this.hostEpoch)
        throw new CommandError(
          "disconnected",
          "Host connection observation was replaced",
        );
      if ((carrier === "grpc" || carrier === "ssh") && previousRelayProject) {
        // Closing the bridge socket does not close the server global-socket relay.
        // New observations wait for this exact old route release before attaching.
        this.hostProject = null;
        this.hostTransport = null;
        this.hostDescriptor = null;
        this.hostGeneration = null;
        await this.releaseOwnedRelay(
          previousRelayProject,
          previousRelayRelease,
          options.trigger ?? "action:connect_host",
        );
        if (epoch !== this.hostEpoch)
          throw new CommandError(
            "disconnected",
            "Host connection observation was replaced",
          );
      }
      let effectiveCarrier: "grpc" | "relay" | "outbound" | "ssh" = carrier;
      let result: HostAttachResult;
      if (carrier === "grpc" || carrier === "ssh") {
        result = await this.attachGrpc(
          projectId,
          bridgeUrl,
          pairingToken,
          options,
        );
        effectiveCarrier =
          result.transport === "ssh"
            ? "ssh"
            : result.transport === "outbound_wss"
              ? "outbound"
              : carrier === "ssh"
                ? "ssh"
                : "grpc";
      } else if (this.outboundSupported && outboundSignalUrl(bridgeUrl)) {
        try {
          result = await this.attachOutbound(
            epoch,
            projectId,
            bridgeUrl,
            pairingToken,
            options,
          );
          effectiveCarrier = result.transport === "grpc" ? "grpc" : "outbound";
        } catch (error) {
          // Only the Server's pre-auth result authorizes fallback. A local signal
          // failure or lost HTTP response cannot prove that Pair was unconsumed.
          if (
            !(error instanceof CommandError) ||
            error.code !== "host_outbound_unavailable"
          )
            throw error;
          if (epoch !== this.hostEpoch) throw error;
          reportDiagnostic(
            "host_transport",
            "outbound_fallback",
            {
              code: "host_outbound_unavailable",
              message:
                "Direct Host connection unavailable; using browser relay",
            },
            undefined,
            "warn",
          );
          result = await this.attachRelay(
            epoch,
            projectId,
            bridgeUrl,
            pairingToken,
            onState,
            options,
          );
        }
      } else {
        result = await this.attachRelay(
          epoch,
          projectId,
          bridgeUrl,
          pairingToken,
          onState,
          options,
        );
      }
      if (epoch !== this.hostEpoch)
        throw new CommandError(
          "disconnected",
          "Host connection observation was replaced",
        );
      if (result.status === "existing_project")
        throw new CommandError(
          "existing_project",
          "This Host workspace already belongs to an existing Project",
          false,
          false,
          {
            existing_project_id: result.existing_project_id,
            descriptor: result.descriptor,
            pairing_token_consumed: result.pairing_token_consumed !== false,
          },
        );
      acquiredRelay =
        effectiveCarrier === "relay"
          ? relayReleaseWitness(result.relay_release)
          : null;
      if (!result.descriptor?.host_id || !result.descriptor?.workspace_id)
        throw new CommandError(
          "invalid_result",
          "Server returned no authenticated Host identity",
        );
      if (result.ready !== true && result.connected !== true)
        throw new CommandError(
          result.reconciliation_error?.code ?? "host_disconnected",
          result.reconciliation_error?.message ??
            "Host route is unavailable after attachment",
          false,
          false,
          {
            readiness: result.readiness,
            reconciliation_error: result.reconciliation_error,
          },
        );
      const generation =
        result.connection_generation ??
        result.readiness?.connection_generation ??
        null;
      const ownsRoute =
        !result.observed_existing ||
        this.ownsHostGeneration(projectId, generation);
      this.hostProject = ownsRoute ? projectId : null;
      this.hostTransport = effectiveCarrier;
      this.hostDescriptor = result.descriptor;
      this.hostGeneration = ownsRoute ? generation : null;
      this.hostRelayRelease = acquiredRelay;
      onState(
        result.ready ? "ready" : "reconciling",
        result.reconciliation_error?.code,
        {
          connection_generation: generation,
          observed_existing: result.observed_existing,
          readiness: result.readiness,
          reconciliation_error: result.reconciliation_error,
        },
      );
      return result.descriptor;
    } catch (error) {
      if (epoch === this.hostEpoch) {
        this.closeRelay();
        if (acquiredRelay) {
          await this.releaseOwnedRelay(
            projectId,
            acquiredRelay,
            "connect_error_cleanup",
          ).catch(() => {});
        }
        if (epoch !== this.hostEpoch) throw error;
        onState(
          "suspended",
          error instanceof CommandError ? error.code : "disconnected",
          { message: error instanceof Error ? error.message : String(error) },
        );
      }
      throw error;
    }
  }

  private async attachOutbound(
    epoch: number,
    projectId: string,
    bridgeUrl: string,
    pairingToken: string | undefined,
    options: {
      directory?: string;
      onlyIfUnattached?: boolean;
      trigger?: HostLifecycleTrigger;
    },
  ): Promise<HostAttachResult> {
    const root = `api/v1/projects/${encodeURIComponent(projectId)}/host/outbound`;
    let offer: OutboundOffer;
    try {
      const started = await this.deps.http<OutboundOffer | HostAttachResult>(
        this.deps.url(`${root}/start`),
        "POST",
        JSON.stringify({
          url: bridgeUrl,
          token: pairingToken?.trim() || undefined,
          directory: options.directory,
          only_if_unattached: options.onlyIfUnattached || undefined,
        }),
        15000,
        "application/json",
        undefined,
        options.trigger ?? "action:connect_host",
      );
      if ("descriptor" in started) return started;
      offer = started;
    } catch (error) {
      // No offer has reached Bridge, so no Pair can have been dispatched.
      if (
        error instanceof CommandError &&
        ["not_found", "unsupported", "host_outbound_unavailable"].includes(
          error.code,
        )
      ) {
        throw new CommandError(
          "host_outbound_unavailable",
          "Server outbound Host carrier is unavailable",
          true,
        );
      }
      throw error;
    }
    const cancel = () =>
      this.deps.http(
        this.deps.url(`${root}/cancel`),
        "POST",
        JSON.stringify({ attempt_id: offer.attempt_id }),
        10000,
        "application/json",
      );
    if (epoch !== this.hostEpoch) {
      await cancel().catch(() => {});
      throw new CommandError(
        "disconnected",
        "Host connection observation was replaced",
      );
    }
    try {
      // A lost signal acknowledgement is ambiguous: finish owns the authoritative
      // phase, and is always consulted before deciding whether fallback is safe.
      await signalOutbound(
        outboundSignalUrl(bridgeUrl)!,
        offer,
        () => epoch === this.hostEpoch,
      ).catch(() => {});
      if (epoch !== this.hostEpoch) {
        await cancel().catch(() => {});
        throw new CommandError(
          "disconnected",
          "Host connection observation was replaced",
        );
      }
      return await this.deps.http<HostAttachResult>(
        this.deps.url(`${root}/finish`),
        "POST",
        JSON.stringify({ attempt_id: offer.attempt_id }),
        40000,
        "application/json",
        undefined,
        options.trigger ?? "action:connect_host",
      );
    } catch (error) {
      await cancel().catch(() => {});
      throw error;
    }
  }

  sshConfigHosts(): Promise<SshConfigCatalog> {
    return this.deps.http(
      this.deps.url("api/v1/host/ssh/config-hosts"),
      "GET",
      undefined,
      15000,
    );
  }

  sshEnsureKeypair(): Promise<SshManagedKeypair> {
    return this.deps.http(
      this.deps.url("api/v1/host/ssh/keygen"),
      "POST",
      JSON.stringify({}),
      15000,
      "application/json",
    );
  }

  sshRemoveKnownHost(host: string, port = 22): Promise<{ removed: boolean }> {
    return this.deps.http(
      this.deps.url("api/v1/host/ssh/known-hosts"),
      "DELETE",
      JSON.stringify({ host, port }),
      15000,
      "application/json",
    );
  }

  sshSaveVaultProfile(
    profile: SshSaveVaultProfileRequest,
  ): Promise<{ profile: SshOwnerProfile; key?: SshOwnerKeyMeta | null }> {
    return this.deps.http(
      this.deps.url("api/v1/host/ssh/vault/profiles"),
      "POST",
      JSON.stringify(profile),
      15000,
      "application/json",
    );
  }

  sshDeleteVaultProfile(id: string): Promise<{ removed: boolean }> {
    return this.deps.http(
      this.deps.url("api/v1/host/ssh/vault/profiles"),
      "DELETE",
      JSON.stringify({ id }),
      15000,
      "application/json",
    );
  }

  sshDeleteVaultKey(id: string): Promise<{ removed: boolean }> {
    return this.deps.http(
      this.deps.url("api/v1/host/ssh/vault/keys"),
      "DELETE",
      JSON.stringify({ id }),
      15000,
      "application/json",
    );
  }

  private async attachGrpc(
    projectId: string,
    bridgeUrl: string,
    pairingToken: string | undefined,
    options: {
      directory?: string;
      onlyIfUnattached?: boolean;
      trigger?: HostLifecycleTrigger;
      ssh?: SshConnectParams;
    },
  ): Promise<HostAttachResult> {
    return this.deps.http<HostAttachResult>(
      this.deps.url(
        `api/v1/projects/${encodeURIComponent(projectId)}/host/connect`,
      ),
      "POST",
      JSON.stringify({
        url: bridgeUrl,
        token: pairingToken?.trim() || undefined,
        directory: options.directory,
        only_if_unattached: options.onlyIfUnattached || undefined,
        ssh: options.ssh,
      }),
      options.ssh || bridgeUrl.startsWith("ssh://") ? 90000 : 60000,
      "application/json",
      undefined,
      options.trigger ?? "action:connect_host",
    );
  }

  private async attachRelay(
    epoch: number,
    projectId: string,
    bridgeUrl: string,
    pairingToken: string | undefined,
    onState: (
      state: HostConnectionState,
      reason?: string,
      details?: NativeHostStateDetails,
    ) => void,
    options: { directory?: string; onlyIfUnattached?: boolean },
  ): Promise<HostAttachResult> {
    const bridge = new WebSocket(bridgeUrl);
    bridge.binaryType = "arraybuffer";
    let established = false;
    const opened = new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => {
        reject(
          new CommandError(
            "connection_timeout",
            t("hostDlg.bridgeTimeout"),
            true,
          ),
        );
        bridge.close();
      }, 10000);
      bridge.onopen = () => {
        clearTimeout(timer);
        resolve();
      };
      bridge.onerror = () => {
        /* The close event reports the failure. */
      };
    });
    const closed = new Promise<never>((_, reject) => {
      bridge.addEventListener("close", () => {
        if (!established)
          reject(new CommandError("disconnected", t("hostDlg.bridgeClosed")));
      });
    });
    try {
      await Promise.race([opened, closed]);
    } catch (error) {
      if (bridge.readyState < WebSocket.CLOSING) bridge.close();
      throw error;
    }
    if (epoch !== this.hostEpoch) {
      if (bridge.readyState < WebSocket.CLOSING) bridge.close();
      throw new CommandError(
        "disconnected",
        "Host connection observation was replaced",
      );
    }
    this.relaySocket = bridge;
    bridge.onmessage = (event) => {
      if (this.relaySocket !== bridge) return;
      const data = event.data;
      if (!(data instanceof ArrayBuffer) || data.byteLength > 131072) return;
      const socket = this.deps.getSocket();
      if (socket?.readyState === WebSocket.OPEN) socket.send(data);
    };
    this.relayForward = (bytes) => {
      if (this.relaySocket === bridge && bridge.readyState === WebSocket.OPEN)
        bridge.send(bytes);
    };
    bridge.addEventListener("close", () => {
      if (this.relaySocket !== bridge || !established) return;
      this.relaySocket = null;
      this.relayForward = null;
      if (epoch !== this.hostEpoch) return;
      onState("suspended", "disconnected", {
        message: t("hostDlg.relayLost"),
      });
      void this.disconnectHost(false, {
        trigger: "relay_lost",
        relayOnly: true,
      });
    });
    const result = await Promise.race([
      this.deps.command<HostAttachResult>("host.relay_attach", {
        project_id: projectId,
        url: bridgeUrl,
        token: pairingToken?.trim() || undefined,
        directory: options.directory,
        only_if_unattached: options.onlyIfUnattached || undefined,
      }),
      closed,
    ]);
    if (epoch !== this.hostEpoch) {
      if (this.relaySocket === bridge) this.closeRelay();
      else if (bridge.readyState < WebSocket.CLOSING) bridge.close();
      throw new CommandError(
        "disconnected",
        "Host connection observation was replaced",
      );
    }
    established = true;
    return result;
  }

  async disconnectHost(
    revoke = false,
    options: {
      backendDetached?: boolean;
      trigger?: HostLifecycleTrigger;
      relayOnly?: boolean;
    } = {},
  ) {
    ++this.hostEpoch;
    const project = this.hostProject;
    const relay = this.hostRelayRelease;
    const transport = this.hostTransport;
    this.hostProject = null;
    this.hostTransport = null;
    this.hostDescriptor = null;
    this.hostGeneration = null;
    this.closeRelay();
    if (project && !options.backendDetached) {
      if (options.relayOnly || (transport === "relay" && !revoke)) {
        await this.releaseOwnedRelay(
          project,
          relay,
          options.trigger ?? "relay_lost",
        );
        return;
      }
      const release = this.deps.http(
        this.deps.url(
          `api/v1/projects/${encodeURIComponent(project)}/host/disconnect`,
        ),
        "POST",
        JSON.stringify({ revoke }),
        60000,
        "application/json",
        undefined,
        options.trigger ?? "action:disconnect_host",
      );
      this.relayRelease = release.catch(() => {});
      await release;
    }
  }
}
