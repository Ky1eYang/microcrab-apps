import { openTransportWebSocket } from "../transport";
import {
  retainPermissionDecisions,
  validatePermissionDecision,
} from "../permission-decisions";
import { validateExecutionHistory } from "../execution-history";
import { reportDiagnostic, silenceDiagnostic } from "../diagnostics";
import { TransportDiagnosticStreak } from "../transport-diagnostics";
import { CommandError } from "../errors";
import { materialize } from "../increments";
import { encodeCommand } from "./codec";
import { BootstrapBuffer } from "./bootstrap";
import {
  ApplicationFrameReader,
  ApplicationFrameWriter,
  DEFAULT_APPLICATION_FRAME_BYTES,
  fitsFrame,
} from "./application-frames";
import type { SessionVaultWireState } from "../session-vault";
import type {
  NativeEvent,
  NativeSnapshot,
  NativeSubscription,
  SessionEventFrame,
} from "../types";

const MAX_PENDING = 64;
const MAX_RETRY_MS = 10_000;
const STABLE_CONNECTION_MS = 5_000;
let nextConnection = 0;

type CloseCause =
  | "stop"
  | "selection_replaced"
  | "resync"
  | "refresh"
  | "opening_timeout"
  | "subscription_refused"
  | "invalid_frame"
  | "connection_error";
export type SessionRecoveryStatus = "recovering" | "failed" | "forbidden";

interface Handlers {
  event: (event: NativeEvent, textBytes: number, wireSequence: number) => void;
  resubscribed?: (subscription: NativeSubscription) => void;
  authRequired?: () => void;
  recovery?: (status: SessionRecoveryStatus | null) => void;
}

function recoveryDelay(attempt: number) {
  const ceiling = Math.min(1000 * 2 ** Math.min(attempt - 1, 4), MAX_RETRY_MS);
  return Math.round(ceiling * (0.5 + Math.random() * 0.5));
}

function mayRecover(error: unknown) {
  return (
    error instanceof CommandError &&
    ([
      "disconnected",
      "timed_out",
      "busy",
      "temporarily_unavailable",
      "unavailable",
    ].includes(error.code) ||
      (error.retryable &&
        ![
          "forbidden",
          "permission_denied",
          "unauthenticated",
          "not_found",
          "invalid_result",
        ].includes(error.code)))
  );
}

function recoverBootstrap(error: unknown) {
  return error instanceof CommandError &&
    ["disconnected", "timed_out", "bootstrap_gap"].includes(error.code);
}

interface Pending {
  resolve: (value: any) => void;
  reject: (error: Error) => void;
  cancelDeadline?: () => void;
  mutation: boolean;
}

/** One socket for one Session selection. Opening subscribes; the first frame is
 * metadata followed by its bounded canonical page, and closing releases the subscription and every
 * executor lease this socket bound. A replacement selection uses a new
 * instance, so this socket stays open until the caller commits that
 * replacement. */
export class SessionSocket {
  private socket: WebSocket | null = null;
  private writer: ApplicationFrameWriter | null = null;
  private reader: ApplicationFrameReader | null = null;
  private pendingPreviewAck = 0;
  private sendingPreviewAck = false;
  private diagnostics = new TransportDiagnosticStreak("session_socket");
  private pending = new Map<string, Pending>();
  private subscription: NativeSubscription | null = null;
  private stopped = false;
  private ready = false;
  private recovery: Promise<NativeSubscription> | null = null;
  private retry: ReturnType<typeof setTimeout> | undefined;
  private attempts = 0;
  private recoveryStatus: SessionRecoveryStatus | null = null;
  private stableSince = 0;
  private needsFreshPage = false;
  private bootstrap?: BootstrapBuffer;
  private vaultUnlockReady: Promise<void> = Promise.resolve();
  private closeCurrent?: (cause: CloseCause, code?: number) => void;
  private handlers!: Handlers;

  constructor(
    private readonly urlFor: (path: string) => string,
    private readonly resumeQuery?: () => {
      history_lineage?: string;
    },
    private readonly appliedBoundary?: (
      subscription: NativeSubscription,
    ) => { applied: number } | undefined,
    private readonly frameBytes?: () => number | undefined,
    private readonly bootstrapBatches?: () => boolean,
    private readonly vaultKeyProvider?: () => Promise<string | null>,
    private readonly onVaultState?: (sessionId: string, vault: SessionVaultWireState) => void,
  ) {}

  awaitVaultUnlock(timeoutMs = 3_000): Promise<void> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<void>((resolve) => {
      timer = setTimeout(resolve, timeoutMs);
    });
    return Promise.race([
      this.vaultUnlockReady.finally(() => clearTimeout(timer)),
      timeout,
    ]);
  }

  private sendVaultUnlockBestEffort(sessionId: string) {
    if (!this.vaultKeyProvider) {
      this.vaultUnlockReady = Promise.resolve();
      return;
    }
    this.vaultUnlockReady = this.vaultKeyProvider()
      .then((keyHex) => {
        if (!keyHex || this.stopped || !this.ready || this.sessionId !== sessionId) {
          return;
        }
        return this.command(
          "vault.unlock",
          { key_hex: keyHex },
          15_000,
          crypto.randomUUID(),
          false,
        ).then((result) => {
          const payload =
            result && typeof result === "object"
              ? (result as {
                  vault_status?: unknown;
                  sealed_vault?: unknown;
                  surrogates?: unknown;
                })
              : undefined;
          const status = payload?.vault_status;
          if (this.stopped || this.sessionId !== sessionId) return;
          if (
            typeof status === "string" &&
            this.onVaultState &&
            (status === "unlocked" ||
              status === "awaiting_caller_key" ||
              status === "caller_key_mismatch" ||
              status === "expired_process_incarnation" ||
              status === "scope_or_integrity_mismatch")
          ) {
            this.onVaultState(sessionId, {
              status,
              sealed_vault:
                typeof payload?.sealed_vault === "string"
                  ? payload.sealed_vault
                  : null,
              surrogates: Array.isArray(payload?.surrogates)
                ? (payload.surrogates as SessionVaultWireState["surrogates"])
                : [],
            });
          }
          if (
            status === "caller_key_mismatch" ||
            status === "scope_or_integrity_mismatch"
          ) {
            console.warn("Vault unlock did not succeed for session", sessionId, status);
          }
        });
      })
      .catch(() => {
        /* Best-effort unlock never tears down the Session subscription. */
      });
  }

  get status() {
    return this.recoveryStatus;
  }

  private setRecovery(status: SessionRecoveryStatus | null) {
    if (this.recoveryStatus === status) return;
    this.recoveryStatus = status;
    this.handlers.recovery?.(status);
  }

  get selectedId() {
    return this.subscription?.snapshot.session.id ?? null;
  }

  private receivedBoundary() {
    return this.resumeQuery?.() ?? {};
  }

  /** The Session this socket subscribed. Commands are valid only while it matches. */
  get sessionId(): string | null {
    return this.ready ? (this.subscription?.snapshot.session.id ?? null) : null;
  }

  /** Opens this socket and resolves with its first `subscribed` frame. A later
   * close of the same selection refreshes the selected latest window. */
  open(
    sessionId: string,
    query: { history_lineage?: string },
    handlers: Handlers,
  ): Promise<NativeSubscription> {
    if (this.socket || this.retry !== undefined || this.recovery)
      return Promise.reject(
        new CommandError("busy", "Session subscription already in progress"),
      );
    this.stopped = false;
    this.handlers = handlers;
    return this.openInitial(sessionId, query);
  }

  private async openInitial(sessionId: string, query: ReturnType<SessionSocket["receivedBoundary"]>) {
    let lastCursor: string | undefined;
    let refreshed = false;
    for (;;) {
      try {
        return await this.start(sessionId, query);
      } catch (error) {
        if (this.stopped || !recoverBootstrap(error)) throw error;
        const cursor = this.bootstrap?.cursor;
        if (cursor && cursor !== lastCursor) {
          lastCursor = cursor;
          query = { history_lineage: this.bootstrap?.lineage };
        } else {
          if (!lastCursor || refreshed) throw error;
          this.bootstrap = undefined;
          refreshed = true;
          query = {};
        }
      }
    }
  }

  private start(
    sessionId: string,
    query: ReturnType<SessionSocket["receivedBoundary"]>,
  ) {
    this.ready = false;
    return new Promise<NativeSubscription>((resolve, reject) => {
      const url = new URL(
        this.urlFor(`api/v1/sessions/${encodeURIComponent(sessionId)}/ws`),
      );
      url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
      url.searchParams.set("protocol", "2");
      const deliveryProgress = this.frameBytes?.() !== undefined;
      if (deliveryProgress) url.searchParams.set("delivery_progress", "true");
      const bootstrapBatches = this.bootstrapBatches?.() === true;
      if (bootstrapBatches) {
        url.searchParams.set("bootstrap_batches", "true");
        if (this.bootstrap?.sessionId === sessionId && this.bootstrap.cursor)
          url.searchParams.set("bootstrap_cursor", this.bootstrap.cursor);
      }
      if (query.history_lineage)
        url.searchParams.set("history_lineage", query.history_lineage);
      const socket = openTransportWebSocket(url);
      const reader = new ApplicationFrameReader();
      const writer = new ApplicationFrameWriter(socket);
      this.socket = socket;
      this.writer = writer;
      this.reader = reader;
      this.pendingPreviewAck = 0;
      this.sendingPreviewAck = false;
      const connection = ++nextConnection;
      const attempt = this.attempts;
      let phase: "opening" | "open" | "initial_page" | "subscribed" = "opening";
      let closeCause: CloseCause | undefined;
      let failure: CommandError | undefined;
      let settled = false;
      let hasPage = false;
      let initial: NativeSubscription | null = null;
      let receivedSequence: number | undefined;
      let closedAt: { applied?: number } | undefined;
      let eventOrder = 0;
      let remaining = 0;
      let bootstrapStart: Record<string, any> | undefined;
      const cursor = () =>
        (phase === "subscribed" && initial
          ? this.appliedBoundary?.(initial)
          : undefined) ?? {
          applied: undefined,
        };
      const close = (cause: CloseCause, code?: number) => {
        if (closeCause) return;
        closeCause = cause;
        closedAt = cursor();
        this.ready = false;
        // A timed-out open cannot later become a valid attachment, even if
        // its transport takes longer to emit the close event.
        clearTimeout(opening);
        reader.reset();
        writer.stop();
        socket.close(code);
      };
      this.closeCurrent = close;
      // Bound the handshake wait. Once the peer announces its initial events,
      // finish that barrier or observe a connection failure.
      const openingTimeout = () => {
        failure = new CommandError(
          "timed_out",
          "Session attachment timed out",
          true,
        );
        close("opening_timeout");
      };
      let opening = setTimeout(openingTimeout, 60_000);
      const recordOpeningProgress = () => {
        clearTimeout(opening);
        opening = setTimeout(openingTimeout, 60_000);
      };
      const complete = (subscription: NativeSubscription) => {
        initial = subscription;
        eventOrder = subscription.sequence;
        receivedSequence = subscription.sequence;
        settled = true;
        phase = "subscribed";
        this.ready = true;
        this.stableSince = performance.now();
        this.diagnostics.connected();
        clearTimeout(opening);
        this.bootstrap = undefined;
        this.subscription = subscription;
        resolve(subscription);
        this.sendVaultUnlockBestEffort(subscription.snapshot.session.id);
      };
      const bootstrapGap = () => {
        failure = new CommandError("bootstrap_gap", "Invalid selected Session bootstrap sequence or window");
        close("invalid_frame", 4002);
      };
      socket.onopen = () => {
        if (!closeCause) phase = "open";
      };
      socket.onmessage = ({ data }) => {
        if (socket !== this.socket || closeCause) return;
        const decoded = reader.push(data, this.frameBytes?.());
        if (decoded.kind === "part") {
          if (!initial) recordOpeningProgress();
          return;
        }
        if (decoded.kind === "error") {
          failure = new CommandError(
            bootstrapStart ? "bootstrap_gap" : "invalid_result",
            "Invalid Session WebSocket frame",
            false,
            false,
            {
              reason: decoded.reason,
            },
          );
          close("invalid_frame", decoded.closeCode);
          return;
        }
        const frame = decoded.frame;
        if (!settled) {
          if (deliveryProgress && !initial && frame.type === "subscription_pending" &&
            frame.v === 1 && frame.session_id === sessionId) {
            recordOpeningProgress();
            return;
          }
          if (frame.type === "error") {
            failure = new CommandError(
              frame.error?.code ?? "unavailable",
              frame.error?.message ?? "Session subscription refused",
              frame.error?.retryable === true,
            );
            close("subscription_refused");
            if (failure.code === "unauthenticated")
              this.handlers.authRequired?.();
            return;
          }
          if (bootstrapBatches && !initial && frame.type === "subscription_bootstrap") {
            if (!bootstrapStart) {
              const selected = frame.sequence === 0 && BootstrapBuffer.start(frame, sessionId, this.bootstrap);
              if (!selected) return bootstrapGap();
              this.bootstrap = selected;
              bootstrapStart = frame;
              phase = "initial_page";
              receivedSequence = frame.sequence;
              recordOpeningProgress();
              return;
            }
            const selected = this.bootstrap!;
            if (frame.v !== 1 || frame.session_id !== sessionId ||
              frame.subscription_id !== bootstrapStart.subscription_id ||
              frame.generation !== bootstrapStart.generation || frame.sequence !== receivedSequence! + 1)
              return bootstrapGap();
            if (frame.stage === "batch") {
              if (!selected.apply(frame)) return bootstrapGap();
              receivedSequence = frame.sequence;
              recordOpeningProgress();
              return;
            }
            const assembled = selected.finish(frame);
            if (!assembled) return bootstrapGap();
            try {
              const subscription = subscriptionOf({
                ...bootstrapStart,
                type: "subscribed",
                sequence: frame.sequence,
                initial_events: 1,
                meta: assembled.snapshot,
                pending: assembled.pending,
              }, sessionId);
              complete({ ...subscription, snapshot: assembled.snapshot });
            } catch (error) {
              failure = error as CommandError;
              close("invalid_frame", 4002);
            }
            return;
          }
          if (bootstrapStart) return bootstrapGap();
          if (initial) {
            if (
              !validEvent(frame) ||
              frame.session_id !== sessionId ||
              frame.subscription_id !== initial.subscription_id ||
              frame.generation !== initial.generation ||
              frame.sequence !== initial.sequence + 1 ||
              ![
                "blocks.page",
                "session.meta",
                "statistics.updated",
                "history.reset",
              ].includes(frame.event)
            ) {
              failure = new CommandError(
                "invalid_result",
                "Invalid initial Session event sequence",
              );
              close("invalid_frame", 4002);
              return;
            }
            receivedSequence = frame.sequence;
            const next = materialize(initial.snapshot, frame.event, frame.data);
            if (next.incomplete) {
              failure = new CommandError(
                "invalid_result",
                "Initial Session page omitted a block body",
              );
              close("invalid_frame", 4002);
              return;
            }
            hasPage ||= frame.event === "blocks.page";
            initial.snapshot = next.view;
            initial.sequence = frame.sequence;
            eventOrder = frame.sequence;
            if (--remaining > 0) return;
            if (!hasPage) {
              failure = new CommandError(
                "invalid_result",
                "Initial Session events omitted the canonical page",
              );
              close("invalid_frame", 4002);
              return;
            }
            complete(initial);
            return;
          }
          try {
            initial = subscriptionOf(frame, sessionId);
          } catch (error) {
            failure = error as CommandError;
            close("invalid_frame", 4002);
            return;
          }
          clearTimeout(opening);
          phase = "initial_page";
          receivedSequence = initial.sequence;
          remaining = frame.initial_events;
          return;
        }
        if (frame.sequence !== (receivedSequence ?? -1) + 1) {
          failure = new CommandError("invalid_result", "Session frame sequence has a gap");
          close("invalid_frame", 4002);
          return;
        }
        receivedSequence = frame.sequence;
        if (frame.type === "result") this.settle(frame);
        else if (validEvent(frame) && frame.session_id === sessionId &&
          frame.subscription_id === initial?.subscription_id && frame.generation === initial.generation) {
          this.handlers.event({ ...frame, sequence: ++eventOrder }, decoded.textBytes, frame.sequence);
        } else close("invalid_frame", 4002);
      };
      socket.onerror = () => {
        // Browsers expose no underlying network error here. Keep the close
        // code as separate evidence; do not guess the peer's initiator.
        if (!settled && !closeCause) {
          failure = new CommandError(
            "disconnected",
            "Session WebSocket unavailable",
            true,
          );
          close("connection_error");
        }
      };
      socket.onclose = ({ code }) => {
        clearTimeout(opening);
        reader.reset();
        writer.stop();
        const current = socket === this.socket;
        const at = closedAt ?? cursor();
        const intentional =
          closeCause === "stop" ||
          closeCause === "selection_replaced" ||
          closeCause === "resync" ||
          closeCause === "refresh";
        const error =
          failure ??
          new CommandError("disconnected", "Session connection lost", true);
        const evidence = {
          code: closeCause === "invalid_frame" ? "invalid_result" : error.code,
          message: intentional
            ? "Session WebSocket closed by browser request"
            : "Session WebSocket closed",
          details: {
            ...error.details,
            connection,
            close_code: code,
            phase,
            cause: closeCause ?? "no_local_close_request",
            reason:
              code === 1006 ? "abnormal_closure_no_close_frame" : "close_event",
            attempt,
            buffered_bytes: socket.bufferedAmount,
            received_sequence: receivedSequence,
            applied_sequence: at.applied,
          },
        };
        if (intentional)
          reportDiagnostic(
            "session_socket",
            "close",
            evidence,
            undefined,
            "info",
          );
        else this.diagnostics.failure("close", evidence);
        if (current) {
          this.socket = null;
          this.writer = null;
          this.reader = null;
          this.closeCurrent = undefined;
          this.ready = false;
        }
        if (!settled) {
          if (intentional || attempt > 0) silenceDiagnostic(error);
          reject(error);
        }
        if (!current) return;
        this.rejectPending();
        if (
          attempt > 0 && query.history_lineage &&
          (closeCause === "resync" || closeCause === "invalid_frame")
        ) {
          this.needsFreshPage = true;
        } else if (
          settled &&
          performance.now() - this.stableSince >= STABLE_CONNECTION_MS
        ) {
          this.attempts = 0;
          this.needsFreshPage = false;
        }
        if (this.continueAfterClose) this.continueAfterClose(!this.stopped);
        else if (!this.stopped && settled) this.scheduleRecovery();
      };
    });
  }

  command<T>(
    method: string,
    params: Record<string, unknown>,
    timeout: number,
    requestId: string,
    mutation = false,
  ): Promise<T> {
    // Admission and send must remain synchronous: selection replacement may
    // retire this socket immediately after issuing its exact lease unbind.
    try {
      return this.commandNative<T>(
        method,
        params,
        timeout,
        requestId,
        mutation,
      ).catch((error) => {
        reportDiagnostic("session_socket", method, error);
        throw error;
      });
    } catch (error) {
      reportDiagnostic("session_socket", method, error);
      return Promise.reject(error);
    }
  }

  private commandNative<T>(
    method: string,
    params: Record<string, unknown>,
    timeout: number,
    requestId: string,
    mutation = false,
  ): Promise<T> {
    const socket = this.socket;
    const writer = this.writer;
    const reader = this.reader;
    if (!this.ready || !writer || !reader || !socket || socket.readyState !== WebSocket.OPEN)
      return Promise.reject(
        new CommandError(
          "disconnected",
          "Not sent: the selected Session connection is not ready",
          true,
        ),
      );
    if (this.pending.size >= MAX_PENDING)
      return Promise.reject(
        new CommandError("limit_exceeded", "Too many pending commands", true),
      );
    const body = encodeCommand(method, params, requestId);
    const limit = this.frameBytes?.();
    if (limit === undefined && !fitsFrame(body, DEFAULT_APPLICATION_FRAME_BYTES))
      return Promise.reject(
        new CommandError("limit_exceeded", "Command exceeds the connection budget"),
      );
    return new Promise<T>((resolve, reject) => {
      const historyRead = method === "session.blocks" || method === "display.blocks";
      const pending: Pending = {
        resolve,
        reject: (error) => {
          reportDiagnostic("session_socket", method, error);
          reject(error);
        },
        mutation,
      };
      this.pending.set(requestId, pending);
      void writer.send(body, limit).then(() => {
        if (historyRead || this.pending.get(requestId) !== pending) return;
        pending.cancelDeadline = reader.responseDeadline(timeout, () => {
          this.pending.delete(requestId);
          pending.reject(new CommandError(
            "timed_out",
            mutation
              ? "Command outcome is unknown. Reconcile the receipt before trying again."
              : "Command timed out",
            true,
            mutation,
          ));
        });
      }, () => {
        if (this.pending.get(requestId) !== pending) return;
        this.pending.delete(requestId);
        pending.reject(new CommandError(
          "disconnected",
          "Connection lost while sending; reconcile the receipt",
          true,
          mutation,
        ));
      });
    });
  }

  acknowledgeDisplay(applied: number): void {
    const writer = this.writer;
    if (!this.ready || !writer) return;
    this.pendingPreviewAck = Math.max(this.pendingPreviewAck, applied);
    if (this.sendingPreviewAck) return;
    this.sendingPreviewAck = true;
    const progress = this.pendingPreviewAck;
    this.pendingPreviewAck = 0;
    void writer.send(
      encodeCommand("display.ack", { applied: progress }, crypto.randomUUID()),
      this.frameBytes?.(),
    ).then(() => {
      if (this.writer !== writer || !this.ready) return;
      this.sendingPreviewAck = false;
      if (this.pendingPreviewAck) this.acknowledgeDisplay(this.pendingPreviewAck);
    }, () => {
      // Closing retires this connection's preview credits.
    });
  }

  /** Closes this socket. The server releases its subscription and executor lease. */
  stop(cause: "stop" | "selection_replaced" = "stop") {
    this.stopped = true;
    this.ready = false;
    this.bootstrap = undefined;
    clearTimeout(this.retry);
    this.retry = undefined;
    this.closeCurrent?.(cause);
    this.rejectPending();
  }

  /** Coalesce resync signals and always wait for the old socket to close. */
  reconnect() {
    if (this.stopped || !this.subscription || !this.ready) return;
    this.beginReplacement("resync");
  }

  /** Explicit refresh joins the in-flight observer or consumes the one retry
   * timer. It never submits any pending command again. */
  refresh(): Promise<NativeSubscription> {
    if (this.recovery) return this.recovery;
    if (this.stopped || !this.subscription)
      return Promise.reject(
        new CommandError(
          "disconnected",
          "Session connection is not ready",
          true,
        ),
      );
    if (this.afterClose) return this.afterClose;
    if (this.ready) {
      this.attempts = 0;
      this.beginReplacement("refresh");
      // The old connection must actually close before opening its replacement.
      return this.afterClose!;
    }
    if (this.socket) {
      // A network close may already be in flight before its event is delivered.
      this.ready = false;
      return this.waitForClose();
    }
    if (this.retry === undefined) this.attempts = 0;
    clearTimeout(this.retry);
    this.retry = undefined;
    return this.reopen();
  }

  private afterClose?: Promise<NativeSubscription>;
  private continueAfterClose?: (resume: boolean) => void;

  private waitForClose() {
    const next = new Promise<NativeSubscription>((resolve, reject) => {
      this.continueAfterClose = (resume) => {
        this.continueAfterClose = undefined;
        this.afterClose = undefined;
        if (resume) this.reopen().then(resolve, reject);
        else
          reject(
            new CommandError(
              "disconnected",
              "Session selection was closed",
              true,
            ),
          );
      };
    });
    this.afterClose = next;
    // A resync may not have a manual caller waiting for its first attempt.
    void next.catch(() => {});
    return next;
  }

  private beginReplacement(cause: "resync" | "refresh") {
    if (cause === "refresh") this.waitForClose();
    this.closeCurrent?.(cause, cause === "resync" ? 4000 : undefined);
    this.rejectPending();
    this.setRecovery("recovering");
  }

  private scheduleRecovery() {
    if (this.stopped || this.retry !== undefined) return;
    this.setRecovery("recovering");
    this.retry = setTimeout(
      () => {
        this.retry = undefined;
        void this.reopen().catch(() => {});
      },
      recoveryDelay(this.attempts + 1),
    );
  }

  private reopen(): Promise<NativeSubscription> {
    if (this.recovery) return this.recovery;
    const sessionId = this.selectedId;
    if (this.stopped || !sessionId)
      return Promise.reject(
        new CommandError("disconnected", "Session selection was closed", true),
      );
    this.attempts++;
    this.setRecovery("recovering");
    const resumeCursor = this.bootstrap?.cursor;
    const query = resumeCursor
      ? { history_lineage: this.bootstrap?.lineage }
      : this.needsFreshPage ? {} : this.receivedBoundary();
    const opening = this.start(sessionId, query).then(
      (subscription) => {
        if (this.stopped || !this.ready || this.subscription !== subscription)
          throw new CommandError(
            "disconnected",
            "Session selection was closed",
            true,
          );
        // The barrier sequence is not a synthetic event. Adopt it before the
        // next live frame; buffered old bytes cannot advance this watermark.
        this.handlers.resubscribed?.(subscription);
        this.setRecovery(null);
        return subscription;
      },
    );
    const attempt = opening.finally(() => {
      if (this.recovery === attempt) this.recovery = null;
    });
    this.recovery = attempt;
    void attempt.catch((error) => {
      if (this.stopped) return;
      if (recoverBootstrap(error) && (this.bootstrap?.cursor || resumeCursor)) {
        if (this.bootstrap?.cursor === resumeCursor) {
          this.bootstrap = undefined;
          this.needsFreshPage = true;
        }
        this.scheduleRecovery();
      } else if (mayRecover(error) || (query.history_lineage && this.needsFreshPage &&
        error instanceof CommandError && error.code === "invalid_result"))
        this.scheduleRecovery();
      else
        this.setRecovery(
          error instanceof CommandError &&
            ["forbidden", "permission_denied"].includes(error.code)
            ? "forbidden"
            : "failed",
        );
    });
    return attempt;
  }

  private settle(frame: Record<string, any>) {
    const pending = this.pending.get(frame.request_id);
    if (!pending) return;
    this.pending.delete(frame.request_id);
    pending.cancelDeadline?.();
    if (frame.ok === true) pending.resolve(frame.data);
    else {
      pending.reject(
        new CommandError(
          frame.error?.code ?? "invalid_result",
          frame.error?.message ?? "Command failed",
          frame.error?.retryable === true,
          frame.error?.code === "outcome_unknown",
          frame.error?.details,
        ),
      );
      if (frame.error?.code === "unauthenticated")
        this.handlers.authRequired?.();
    }
  }

  private rejectPending() {
    for (const value of this.pending.values()) {
      value.cancelDeadline?.();
      const error = new CommandError(
        "disconnected",
        value.mutation
          ? "Connection lost after sending; the command outcome is unknown"
          : "Connection lost",
        true,
        value.mutation,
      );
      if (this.stopped || !this.socket) silenceDiagnostic(error);
      value.reject(error);
    }
    this.pending.clear();
  }
}

function subscriptionOf(
  frame: Record<string, any>,
  sessionId: string,
): NativeSubscription {
  const reject = (reason: string): never => {
    throw new CommandError(
      "invalid_result",
      `Invalid Session subscription: ${reason}; retry loading the session`,
      true,
      false,
      { reason },
    );
  };
  const checks: [boolean, string][] = [
    [frame.type === "subscribed", "type: expected subscribed"],
    [frame.v === 1, "v: expected protocol version 1"],
    [
      typeof frame.subscription_id === "string" && !!frame.subscription_id,
      "subscription_id: expected nonempty string",
    ],
    [
      typeof frame.generation === "string" && !!frame.generation,
      "generation: expected nonempty string",
    ],
    [
      Number.isSafeInteger(frame.sequence) && frame.sequence >= 0,
      "sequence: expected nonnegative safe integer",
    ],
    [
      frame.session_id === sessionId,
      "session_id: expected selected Session identity",
    ],
    [
      Number.isSafeInteger(frame.initial_events) && frame.initial_events >= 1,
      "initial_events: expected a positive safe integer",
    ],
    [
      frame.meta?.session?.id === sessionId,
      "meta.session.id: expected selected Session identity",
    ],
    [Array.isArray(frame.meta?.operations), "meta.operations: expected array"],
    [
      typeof frame.meta?.executions_omitted === "boolean",
      "meta.executions_omitted: expected boolean",
    ],
    [
      ["fresh", "reset"].includes(frame.resume?.mode),
      "resume.mode: expected fresh or reset",
    ],
  ];
  for (const [valid, reason] of checks) if (!valid) reject(reason);
  try {
    if (frame.pending?.permissions?.decisions !== undefined)
      retainPermissionDecisions(
        [],
        frame.pending.permissions.decisions,
        sessionId,
      );
  } catch (error) {
    reject(`pending.permissions.decisions: ${(error as Error).message}`);
  }
  try {
    if (!(
      frame.meta.executions === null && frame.meta.executions_omitted === true
    ))
      validateExecutionHistory(frame.meta.executions, sessionId);
  } catch (error) {
    reject(`meta.${(error as Error).message}`);
  }
  return {
    subscription_id: frame.subscription_id,
    generation: frame.generation,
    sequence: frame.sequence,
    snapshot: { ...frame.meta, messages: [] } as NativeSnapshot,
    pending: frame.pending,
    resume: frame.resume,
  };
}

// Record completeness keeps runtime validation aligned with the typed vocabulary.
const EVENT_NAMES = {
  "session.meta": true,
  "blocks.page": true,
  "blocks.upsert": true,
  "history.reset": true,
  session: true,
  turn: true,
  tool: true,
  model_observation: true,
  control_model: true,
  "display.dirty": true,
  "display.unavailable": true,
  "executions.updated": true,
  "statistics.updated": true,
  compaction: true,
  "permission.requested": true,
  "permission.updated": true,
  "permission.settled": true,
  "round_limit.requested": true,
  "round_limit.settled": true,
  "client_tools.lease_changed": true,
  "client_tool.requested": true,
  "client_tool.prepared": true,
  "client_tool.paused": true,
  "client_tool.settled": true,
  "client_tool.cancel_requested": true,
  "audit.available": true,
  "child.display.available": true,
  "child.display.unavailable": true,
  "child.status": true,
  "child.permission.updated": true,
  host_detached: true,
  host_connection: true,
  "session.slash_catalog_updated": true,
  resync_required: true,
} satisfies Record<SessionEventFrame["event"], true>;

function validEvent(frame: Record<string, any>): frame is NativeEvent {
  if (frame.event === "permission.settled") {
    try {
      validatePermissionDecision(frame.data, frame.session_id);
    } catch {
      return false;
    }
  }
  if (frame.event === "executions.updated") {
    try {
      validateExecutionHistory(frame.data?.items, frame.session_id);
    } catch {
      return false;
    }
  }
  if (
    frame.event === "session.meta" &&
    Object.hasOwn(frame.data ?? {}, "executions")
  ) {
    try {
      if (!(
        frame.data.executions === null && frame.data.executions_omitted === true
      ))
        validateExecutionHistory(frame.data.executions, frame.session_id);
    } catch {
      return false;
    }
  }
  return (
    frame.type === "event" &&
    frame.v === 1 &&
    typeof frame.subscription_id === "string" &&
    typeof frame.generation === "string" &&
    Number.isSafeInteger(frame.sequence) &&
    frame.sequence >= 0 &&
    typeof frame.session_id === "string" &&
    typeof frame.event === "string" &&
    Object.prototype.hasOwnProperty.call(EVENT_NAMES, frame.event)
  );
}
