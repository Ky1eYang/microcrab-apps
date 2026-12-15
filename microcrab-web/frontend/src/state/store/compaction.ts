import { CommandError } from "../../client/api";
import { wireFailure } from "../../client/failure";
import type {
  AppState,
  CompactLifecycle,
  NativeOperation,
  NativeSnapshot,
  NativeSubscription,
} from "../../client/types";
import { t } from "../../i18n";

export interface CompactionControllerDeps {
  getState: () => AppState;
  prepareRebuild: (id: string) => Promise<void>;
  update: (value: Partial<AppState>) => void;
  getLifecycle: () => number;
  getComposerRoute: () => number;
  getDraftEpoch: () => number;
  getSubscription: () => NativeSubscription | null;
  refreshSelected: (id: string) => Promise<void>;
  supports: (method: string) => boolean;
  editableComposer: () => boolean;
  clearComposer: () => void;
  snapshot: (snapshot: NativeSnapshot) => void;
  call: <T = any>(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
  ) => Promise<T>;
}

/** Coordinates manual compaction, auto-compaction/agent-init recovery, and compaction receipts. */
export class CompactionController {
  private compactTerminal = new Set<string>();
  private compactDraft: {
    operationId: string;
    text: string;
    epoch: number;
  } | null = null;
  private recoveryActive = new Set<string>();
  private recoveryRequests = new Map<
    string,
    { operationId: string; method: string }
  >();

  constructor(private readonly deps: CompactionControllerDeps) {}

  hasPendingRecovery() {
    return this.recoveryRequests.size > 0 || this.recoveryActive.size > 0;
  }

  isRecoveryActive(sessionId: string): boolean {
    return this.recoveryActive.has(sessionId);
  }

  hasRecoveryRequest(sessionId: string): boolean {
    return this.recoveryRequests.has(sessionId);
  }

  getRecoveryRequest(sessionId: string) {
    return this.recoveryRequests.get(sessionId);
  }

  clearRecovery() {
    this.recoveryRequests.clear();
    this.recoveryActive.clear();
  }

  syncCompact(snapshot: NativeSnapshot) {
    const current = this.deps.getState().compactOperation;
    const operations = snapshot.operations.filter(
      (operation) => operation.method === "session.compact",
    );
    const active = operations.find(
      (operation) =>
        ["accepted", "running"].includes(operation.status) &&
        !this.compactTerminal.has(operation.id),
    );
    if (active) {
      this.deps.update({
        compactInflight: true,
        compactOperation: {
          operation_id: active.id,
          sessionId: snapshot.session.id,
          instruction:
            current?.operation_id === active.id ? current.instruction : "",
          status: "running",
        },
      });
    } else if (current?.sessionId === snapshot.session.id) {
      const receipt = operations.find(
        (operation) => operation.id === current.operation_id,
      );
      if (
        receipt &&
        !["accepted", "running", "unknown"].includes(receipt.status)
      )
        this.compactLifecycle(snapshot.session.id, {
          operation_id: receipt.id,
          status:
            receipt.status === "completed"
              ? "completed"
              : receipt.status === "cancelled"
                ? "cancelled"
                : "failed",
          error: (receipt.result as any)?.error,
        });
    } else
      this.deps.update({ compactInflight: false, compactOperation: null });
  }

  compactLifecycle(sessionId: string, event: CompactLifecycle) {
    const state = this.deps.getState();
    if (sessionId !== state.sessionId) return;
    const prior = state.compactOperation;
    if (
      event.status === "running" &&
      this.compactTerminal.has(event.operation_id)
    )
      return;
    if (
      prior?.sessionId === sessionId &&
      prior.operation_id !== event.operation_id &&
      prior.status === "running"
    )
      return;
    const terminal = event.status !== "running";
    if (terminal) this.compactTerminal.add(event.operation_id);
    this.deps.update({
      compactInflight: !terminal,
      compactOperation: {
        ...event,
        sessionId,
        instruction:
          prior?.operation_id === event.operation_id ? prior.instruction : "",
      },
      transcript: { ...state.transcript, compactionActive: !terminal },
    });
    if (
      event.status === "completed" &&
      this.compactDraft?.operationId === event.operation_id &&
      this.compactDraft.epoch === this.deps.getDraftEpoch() &&
      this.deps.getState().composer === this.compactDraft.text
    )
      this.deps.clearComposer();
    if (terminal && this.compactDraft?.operationId === event.operation_id)
      this.compactDraft = null;
  }

  async recoverSession(
    method: "session.retry_agent_init" | "session.retry_auto_compaction",
  ) {
    const state = this.deps.getState();
    const id = state.sessionId,
      snapshot = this.deps.getSubscription()?.snapshot;
    if (
      !id ||
      snapshot?.session.id !== id ||
      snapshot.session.archived ||
      this.recoveryActive.has(id) ||
      state.transcript.sessionStatus === "running"
    )
      throw Error(t("sessionRecovery.unavailable"));
    const previous = this.recoveryRequests.get(id);
    if (previous && previous.method !== method)
      throw Error(t("sessionRecovery.checkFirst"));
    const operationId = previous?.operationId ?? crypto.randomUUID(),
      cycle = this.deps.getLifecycle();
    const request = { operationId, method };
    this.recoveryRequests.set(id, request);
    const current = () => this.recoveryRequests.get(id) === request &&
      cycle === this.deps.getLifecycle() && this.deps.getState().sessionId === id;
    this.recoveryActive.add(id);
    this.deps.update({
      sessionRecoveryPending: true,
      sessionRecoveryUnknown: !!previous,
    });
    try {
      if (previous) {
        const receipt = await this.deps.call<NativeOperation>(
          "turn.get",
          { operation_id: operationId },
          id,
        );
        if (!current()) return;
        if (
          receipt.session_id !== id ||
          receipt.id !== operationId ||
          receipt.method !== method
        )
          throw Error(t("sessionRecovery.checkFirst"));
        if (method === "session.retry_agent_init") {
          if (!["completed", "failed", "interrupted", "cancelled"].includes(receipt.status)) return;
          // A terminal receipt is not a Session view. Read the current revision
          // before permitting another attempt, even when the prior one failed.
          await this.deps.refreshSelected(id);
          if (!current()) return;
          if (receipt.status !== "completed") {
            const error = wireFailure((receipt.result as { error?: unknown } | null)?.error);
            this.recoveryRequests.delete(id);
            throw new CommandError(error.code, error.message, false, false, error.details);
          }
        } else if (["accepted", "running", "unknown"].includes(receipt.status)) return;
      } else {
        if (method === "session.retry_agent_init") {
          await this.deps.prepareRebuild(id);
          if (!current()) throw Error(t("sessionRecovery.unavailable"));
        }
        const result = await this.deps.call<
          NativeSnapshot | { compacted: boolean }
        >(
          method,
          {
            operation_id: operationId,
            expected_revision: snapshot.session.revision,
          },
          id,
        );
        if (
          method === "session.retry_agent_init" &&
          "session" in result &&
          current() && result.session.id === id
        )
          this.deps.snapshot(result);
      }
      if (this.recoveryRequests.get(id) === request) this.recoveryRequests.delete(id);
    } catch (error) {
      if (this.recoveryRequests.get(id) === request && !previous &&
          !(error instanceof CommandError && error.outcomeUnknown))
        this.recoveryRequests.delete(id);
      throw error;
    } finally {
      if (!this.recoveryRequests.has(id) || this.recoveryRequests.get(id) === request)
        this.recoveryActive.delete(id);
      if (
        cycle === this.deps.getLifecycle() &&
        this.deps.getState().sessionId === id
      )
        this.deps.update({
          sessionRecoveryPending: false,
          sessionRecoveryUnknown: this.recoveryRequests.has(id),
        });
    }
  }

  async compact(instruction: string, sourceDraft?: string) {
    const state = this.deps.getState();
    const id = state.sessionId,
      selected = state.sessions.find((item) => item.id === id);
    if (
      !id ||
      !this.deps.supports("session.compact") ||
      !this.deps.editableComposer() ||
      selected?.archived ||
      state.transcript.sessionStatus !== "idle" ||
      state.transcript.inboxActive ||
      state.compactInflight ||
      state.isCreatingSession ||
      state.modeSelectionPending
    )
      throw Error(t("composer.compact.unavailable"));
    if (new TextEncoder().encode(instruction).byteLength > 32768)
      throw Error(t("composer.compact.tooLarge"));
    const operationId = crypto.randomUUID(),
      cycle = this.deps.getLifecycle(),
      route = this.deps.getComposerRoute();
    if (sourceDraft !== undefined)
      this.compactDraft = {
        operationId,
        text: sourceDraft,
        epoch: this.deps.getDraftEpoch(),
      };
    this.deps.update({
      compactInflight: true,
      compactOperation: {
        sessionId: id,
        operation_id: operationId,
        instruction,
        status: "running",
      },
    });
    try {
      const snapshot = await this.deps.call<NativeSnapshot>(
        "session.compact",
        { instruction, operation_id: operationId },
        id,
      );
      if (
        cycle !== this.deps.getLifecycle() ||
        route !== this.deps.getComposerRoute() ||
        id !== this.deps.getState().sessionId
      )
        return;
      const current = this.deps
        .getState()
        .sessions.find((item) => item.id === id);
      if (snapshot.session.revision >= (current?.revision ?? 0))
        this.deps.snapshot(snapshot);
    } catch (error) {
      if (
        cycle === this.deps.getLifecycle() &&
        route === this.deps.getComposerRoute() &&
        id === this.deps.getState().sessionId
      ) {
        if (this.compactTerminal.has(operationId)) return;
        if (error instanceof CommandError && error.outcomeUnknown) {
          this.deps.update({
            compactOperation: {
              ...this.deps.getState().compactOperation!,
              outcomeUnknown: true,
            },
          });
          void this.deps
            .call<NativeOperation>(
              "turn.get",
              { operation_id: operationId },
              id,
            )
            .then((receipt) => {
              if (
                cycle !== this.deps.getLifecycle() ||
                route !== this.deps.getComposerRoute() ||
                id !== this.deps.getState().sessionId ||
                receipt.session_id !== id ||
                receipt.id !== operationId ||
                receipt.method !== "session.compact"
              )
                return;
              if (
                ["accepted", "running"].includes(receipt.status) &&
                !this.compactTerminal.has(operationId)
              )
                this.deps.update({
                  compactOperation: {
                    ...this.deps.getState().compactOperation!,
                    outcomeUnknown: false,
                  },
                });
              if (
                !["accepted", "running", "unknown"].includes(receipt.status)
              )
                this.compactLifecycle(id, {
                  operation_id: receipt.id,
                  status:
                    receipt.status === "completed"
                      ? "completed"
                      : receipt.status === "cancelled"
                        ? "cancelled"
                        : "failed",
                  error: (receipt.result as any)?.error,
                });
            })
            .catch(() => {
              /* Uncertain admission remains blocked until snapshot/receipt reconciliation. */
            });
        } else
          this.compactLifecycle(id, {
            operation_id: operationId,
            status: "failed",
            error: {
              code: error instanceof CommandError ? error.code : "failed",
              message: error instanceof Error ? error.message : String(error),
            },
          });
      }
      throw error;
    }
  }
}
