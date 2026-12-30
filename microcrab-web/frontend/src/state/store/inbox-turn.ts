import { CommandError, type ApiClient } from "../../client/api";
import { advertisedFrameBytes } from "../../client/socket/application-frames";
import { failureText } from "../../client/failure";
import { isDirectUserSource } from "../../client/input-source";
import { createBlock, projectRetryReceipt } from "../../client/projector";
import { observeTurnLifecycle } from "../../client/turn-lifecycle";
import { traceEvent } from "../../client/trace";
import {
  buildSealedVaultDeltaForText,
  promoteDraftPendingSecrets,
} from "../../client/session-vault";
import { expandComposerSecretTokens } from "../../client/composer-secret-tokens";
import type {
  AgentInfo,
  AppAction,
  AppState,
  BlockAttachment,
  ComposerImage,
  BrowserHostFlavor,
  NativeOperation,
  NativePart,
  NativeSession,
} from "../../client/types";
import { t } from "../../i18n";
import type { ClientPlugins, PluginInput } from "../client-plugins";
import {
  draftParts,
  parseComposerSlashBatch,
  turnFitsBudget,
  type ComposerSlashBatch,
} from "../composer-draft";
import { hostReadiness } from "../host-readiness";
import {
  restoredImages,
  uploadDraftImages,
  uploadInputImages,
} from "../image-attachments";
import {
  inboxInputEditable,
  inboxItemKey,
  inboxMutationBusy,
  sessionInboxMutationBusy,
} from "../inbox-draft";
import type { ClientToolDefinition } from "../../client/client-tools";

const OPEN_RECEIPT = new Set(["unknown", "accepted", "running"]);
const FAILED_RECEIPT = new Set(["failed", "cancelled", "interrupted"]);

interface InputAdmission {
  operationId: string;
  method: "turn.queue" | "turn.steer";
  text: string;
  imageIds: string[];
  epoch: number;
  route: number;
  status?: NativeOperation["status"];
  observed?: () => void;
  onAdmitted?: () => void;
}

function sameImageIds(images: { id: string }[], ids: string[]) {
  return (
    images.length === ids.length &&
    images.every((image, index) => image.id === ids[index])
  );
}

export interface InboxAndSubmissionDeps {
  getState: () => AppState;
  openObservedCreation: (id: string) => Promise<void> | undefined;
  update: (value: Partial<AppState>) => void;
  getApi: () => ApiClient;
  getPlugins: () => ClientPlugins;
  getLifecycle: () => number;
  getAttaching: () => number;
  getComposerRoute: () => number;
  getDraftEpoch: () => number;
  editableComposer: () => boolean;
  clearComposer: () => void;
  toast: (text: string, kind?: string) => void;
  call: <T = any>(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
  ) => Promise<T>;
  compact: (instruction: string, sourceDraft?: string) => Promise<void>;
  draftAgentRow: (name: string, renderedRow?: AgentInfo) => AgentInfo | undefined;
  toolDefinitions: () => ClientToolDefinition[];
  upsert: (session: NativeSession) => void;
  attach: (
    sessionId: string,
    silent?: boolean,
    loadMore?: boolean,
    preserveComposer?: boolean,
    activateRuntime?: boolean,
  ) => Promise<void>;
  getDraftFlavor: () => BrowserHostFlavor | undefined;
  ensureDraftConversationId: () => string;
  getDraftConversationId: () => string | null;
  connectBrowserConversation: (id: string, draft?: boolean) => Promise<void>;
  getInterruptFence: () => { sessionId: string; settled: Promise<void> } | null;
  captureImageFallbacks: (
    sessionId: string,
    operationId: string,
    images: ComposerImage[],
  ) => BlockAttachment[];
  reconcileImageFallbacks: (
    sessionId: string,
    operationId: string,
    prepared: ComposerImage[],
    parts: NativePart[],
  ) => BlockAttachment[];
  promoteImageFallbacks: (sessionId: string, operationId: string) => void;
  retireImageFallbacks: (operationId: string) => void;
}

/** Coordinates turn submission, retry receipts, and inbox queue/steer/edit reconciliation. */
export class InboxAndSubmissionController {
  private unknownSubmissions = new Map<string, InputAdmission>();
  private inboxRequests = new Map<string, InputAdmission>();
  private retryRequests = new Map<
    string,
    { operationId: string; route: number; history: string }
  >();
  private inboxEdits = new Map<
    string,
    {
      key: string;
      sessionId: string;
      inboxId: string;
      method: string;
      route: number;
      expectedRevision: number;
      take: boolean;
      epoch: number;
      observed?: boolean;
      terminalPayloadRead?: boolean;
    }
  >();
  private waitingSubmit = false;

  constructor(private readonly deps: InboxAndSubmissionDeps) {}

  hasPendingOperations() {
    return this.waitingSubmit || this.unknownSubmissions.size > 0 ||
      this.inboxRequests.size > 0 || this.retryRequests.size > 0 ||
      this.inboxEdits.size > 0;
  }

  hasInboxRequest(sessionId: string) {
    return this.inboxRequests.has(sessionId);
  }

  hasRetryRequest(sessionId: string) {
    return this.retryRequests.has(sessionId);
  }

  setRetryRequest(
    sessionId: string,
    entry: { operationId: string; route: number; history: string },
  ) {
    this.retryRequests.set(sessionId, entry);
  }

  deleteRetryRequest(sessionId: string) {
    this.retryRequests.delete(sessionId);
  }

  hasUnknownSubmission(sessionId: string) {
    return this.unknownSubmissions.has(sessionId);
  }

  async readCreation(operationId: string, conversationId?: string) {
    const receipt = await this.deps.call<NativeOperation>(
      "session.create.operation", { operation_id: operationId },
    );
    const session = receipt?.result as NativeSession | null;
    if (receipt?.id !== operationId || receipt.method !== "session.create" ||
        !receipt.session_id || (conversationId && receipt.session_id !== conversationId) ||
        (receipt.status === "completed" && session?.id !== receipt.session_id) ||
        !(OPEN_RECEIPT.has(receipt.status) || FAILED_RECEIPT.has(receipt.status) || receipt.status === "completed"))
      throw Error(t("conversation.creationMismatch"));
    if (receipt.status === "completed") return { session: session! };
    if (FAILED_RECEIPT.has(receipt.status)) {
      const result = receipt.result as { error?: {
        message?: string; code?: string; details?: Record<string, unknown>;
      } } | null;
      const failure = result?.error;
      const persisted = receipt.status === "interrupted" ||
        failure?.details?.creation_session_id === receipt.session_id;
      return { failure: new CommandError(failure?.code ?? "operation_interrupted",
        failure?.message || t("error.session.createRejected"), false, false,
        persisted ? { ...failure?.details, creation_session_id: receipt.session_id } : undefined) };
    }
    return {};
  }

  private async observeCreation(operationId: string, current: () => boolean) {
    this.deps.toast(t("error.session.createUnknownCheck"));
    // Each GET has the normal read deadline. Never extend the wait indefinitely.
    for (let attempt = 0; attempt < 3 && current(); attempt++) {
      const pending = this.deps.getState().pendingSessionCreation!;
      let result;
      try {
        result = await this.readCreation(operationId, pending.conversationId);
      } catch (error) {
        if (current()) this.deps.update({ pendingSessionCreation: { ...pending,
          stopped: error instanceof CommandError ? failureText(error) : String(error) } });
        return;
      }
      if (!current()) return;
      if (result.failure) throw result.failure;
      if (result.session) return result.session;
      if (attempt < 2) await new Promise((resolve) => setTimeout(resolve, 1500));
      else this.deps.update({ pendingSessionCreation: { ...pending,
        stopped: t("conversation.creationAccepted") } });
    }
  }

  clearAll() {
    this.unknownSubmissions.clear();
    this.retryRequests.clear();
    this.inboxRequests.clear();
    this.inboxEdits.clear();
  }

  private async observeInboxEdit(operationId: string, terminalPayload = false) {
    const request = this.inboxEdits.get(operationId);
    if (
      !request ||
      (terminalPayload ? request.terminalPayloadRead : request.observed)
    )
      return;
    if (terminalPayload) request.terminalPayloadRead = true;
    else request.observed = true;
    const cycle = this.deps.getLifecycle();
    try {
      const receipt = await this.deps.call<NativeOperation>(
        "turn.get",
        { operation_id: operationId },
        request.sessionId,
      );
      if (cycle === this.deps.getLifecycle())
        this.reconcileSubmission(receipt);
    } catch {
      /* One observation only; later full terminal receipts may still settle. */
    }
  }

  // A turn event or snapshot can settle admission before the correlated reply.
  // Resolve the same dispatch once, regardless of which arrives first. Draft
  // ownership is checked separately when reconciling the terminal receipt.
  private async awaitAdmission(
    request: InputAdmission,
    sessionId: string,
    params?: {
      input: PluginInput;
      activate_if_idle?: true;
      sealed_vault_delta?: string;
    },
  ) {
    if (request.status) return;
    const cycle = this.deps.getLifecycle();
    const observed = new Promise<void>((resolve) => {
      request.observed = resolve;
    });
    try {
      const receipt = await Promise.race([
        observed,
        this.deps.call<NativeOperation>(
          params ? request.method : "turn.get",
          { ...params, operation_id: request.operationId },
          sessionId,
        ),
      ]);
      if (request.status || cycle !== this.deps.getLifecycle()) return;
      if (
        !receipt ||
        receipt.id !== request.operationId ||
        receipt.session_id !== sessionId ||
        receipt.method !== request.method
      )
        throw new CommandError(
          "outcome_unknown",
          "Input admission receipt mismatch",
          true,
          true,
        );
      this.reconcileSubmission(receipt);
    } finally {
      request.observed = undefined;
    }
  }

  // A single observation may still be open when dispatch returns. Keep the
  // immediate-input intent on its exact request until a terminal receipt
  // retires it, even if the HTTP read and the command have both finished.
  private settleAdmission(request: InputAdmission, receipt: NativeOperation) {
    request.status = receipt.status;
    request.observed?.();
    const { onAdmitted, route } = request;
    if (!onAdmitted || receipt.status !== "completed") return;
    const cycle = this.deps.getLifecycle();
    queueMicrotask(() => {
      const state = this.deps.getState();
      if (
        cycle === this.deps.getLifecycle() &&
        route === this.deps.getComposerRoute() &&
        receipt.session_id === state.sessionId &&
        !state.agentInitRetryRequired
      )
        onAdmitted();
    });
  }

  reconcileSubmission(receipt: NativeOperation) {
    if (!OPEN_RECEIPT.has(receipt.status))
      this.deps.getPlugins().forget(receipt.id);
    const composerRoute = this.deps.getComposerRoute();
    const draftEpoch = this.deps.getDraftEpoch();
    const edit = this.inboxEdits.get(receipt.id);
    if (
      edit &&
      receipt.session_id === edit.sessionId &&
      receipt.method === edit.method &&
      !OPEN_RECEIPT.has(receipt.status)
    ) {
      const result = receipt.result as {
        item?: {
          input?: NonNullable<AppState["inboxRetrieved"]>[string]["input"];
        };
        error?: { message?: string };
      } | null;
      if (
        edit.take &&
        receipt.status === "completed" &&
        !result?.item?.input?.parts
      ) {
        void this.observeInboxEdit(receipt.id, true);
        return;
      }
      this.inboxEdits.delete(receipt.id);
      if (edit.take && receipt.status === "completed") {
        const input = result?.item?.input;
        if (input?.parts) {
          this.deps.update({
            inboxRetrieved: {
              ...this.deps.getState().inboxRetrieved,
              [edit.sessionId]: { operationId: receipt.id, input },
            },
          });
          const latest = this.deps.getState();
          if (
            edit.route === composerRoute &&
            edit.epoch === draftEpoch &&
            edit.sessionId === latest.sessionId &&
            edit.inboxId === latest.transcript.inboxId
          )
            this.restoreInboxInput();
        }
      }
      const latestForEdit = this.deps.getState();
      const prior = latestForEdit.inboxMutations?.[edit.key];
      if (prior?.operationId === receipt.id) {
        const reason = result?.error?.message;
        if (
          receipt.status !== "completed" &&
          edit.sessionId === latestForEdit.sessionId &&
          edit.route === composerRoute
        )
          this.deps.toast(
            t("composer.inbox.mutationFailed", {
              reason: reason ?? receipt.status,
            }),
            "error",
          );
        this.deps.update({
          inboxMutations: {
            ...latestForEdit.inboxMutations,
            [edit.key]: {
              ...prior,
              status: receipt.status,
              error:
                receipt.status === "completed"
                  ? undefined
                  : t("composer.inbox.mutationFailed", {
                      reason: reason ?? receipt.status,
                    }),
            },
          },
        });
      }
    }
    const inbox = this.inboxRequests.get(receipt.session_id);
    if (
      inbox &&
      receipt.id === inbox.operationId &&
      receipt.method === inbox.method &&
      !OPEN_RECEIPT.has(receipt.status)
    ) {
      this.settleAdmission(inbox, receipt);
      this.inboxRequests.delete(receipt.session_id);
      if (FAILED_RECEIPT.has(receipt.status))
        this.deps.retireImageFallbacks(receipt.id);
      const latestForInbox = this.deps.getState();
      if (receipt.session_id === latestForInbox.sessionId) {
        if (
          receipt.status === "completed" &&
          inbox.epoch === draftEpoch &&
          inbox.route === composerRoute &&
          latestForInbox.composer === inbox.text &&
          !latestForInbox.imageIntakePending &&
          sameImageIds(latestForInbox.composerImages, inbox.imageIds)
        )
          this.deps.clearComposer();
        this.deps.update({ inboxPending: false });
        if (FAILED_RECEIPT.has(receipt.status)) {
          const reason =
            (receipt.result as { error?: { message?: string } } | null)?.error
              ?.message ?? receipt.status;
          this.deps.toast(t("composer.inbox.failed", { reason }), "error");
        }
      }
    }
    const retry = this.retryRequests.get(receipt.session_id);
    if (
      receipt.method === "turn.retry" &&
      retry &&
      receipt.id === retry.operationId &&
      receipt.status !== "unknown"
    ) {
      const latestForRetry = this.deps.getState();
      if (
        receipt.session_id === latestForRetry.sessionId &&
        retry.route === composerRoute &&
        retry.history === JSON.stringify(latestForRetry.history)
      )
        projectRetryReceipt(latestForRetry.transcript, receipt);
      this.retryRequests.delete(receipt.session_id);
      if (receipt.session_id === latestForRetry.sessionId)
        this.deps.update({
          retryPending: false,
          retryOperationId:
            receipt.status === "failed" &&
            latestForRetry.retryOperationId === receipt.id
              ? receipt.id
              : null,
        });
    }
    const pending = this.unknownSubmissions.get(receipt.session_id);
    if (
      !pending ||
      receipt.id !== pending.operationId ||
      receipt.method !== pending.method ||
      OPEN_RECEIPT.has(receipt.status)
    )
      return;
    this.settleAdmission(pending, receipt);
    this.unknownSubmissions.delete(receipt.session_id);
    if (FAILED_RECEIPT.has(receipt.status))
      this.deps.retireImageFallbacks(receipt.id);
    // Queue completion certifies retention in the inbox, never model completion.
    if (
      receipt.session_id === this.deps.getState().sessionId &&
      receipt.status === "completed"
    ) {
      const currentTranscript = this.deps.getState().transcript;
      const optimistic = currentTranscript.blocks.find(
        (block) =>
          block.temporary &&
          block.role === "user" &&
          isDirectUserSource(block.payload.source) &&
          block.operationId === receipt.id,
      );
      if (optimistic && optimistic.submissionStatus !== "admitted")
        this.deps.update({
          transcript: {
            ...currentTranscript,
            blocks: currentTranscript.blocks.map((block) =>
              block === optimistic
                ? { ...block, submissionStatus: "admitted" }
                : block,
            ),
          },
        });
    }
    const latestAfter = this.deps.getState();
    if (receipt.session_id !== latestAfter.sessionId) return;
    if (
      receipt.status === "completed" &&
      pending.epoch === draftEpoch &&
      pending.route === composerRoute &&
      latestAfter.composer === pending.text &&
      !latestAfter.imageIntakePending &&
      sameImageIds(latestAfter.composerImages, pending.imageIds)
    )
      this.deps.clearComposer();
    if (
      FAILED_RECEIPT.has(receipt.status) &&
      pending.route === composerRoute
    ) {
      const error = (
        receipt.result as { error?: { code?: string; message?: string } } | null
      )?.error;
      const reason =
        error?.code === "continuation_pending"
          ? failureText(error)
          : (error?.message ?? t(`execution.status.${receipt.status}`));
      this.deps.update({
        transcript: {
          ...latestAfter.transcript,
          blocks: latestAfter.transcript.blocks.filter(
            (block) =>
              !(
                block.temporary &&
                block.role === "user" &&
                isDirectUserSource(block.payload.source) &&
                block.operationId === receipt.id
              ),
          ),
        },
      });
      this.deps.toast(t("composer.submit.failed", { reason }), "error");
    }
    this.deps.update({ isCreatingSession: false });
  }

  restoreInboxInput() {
    const state = this.deps.getState();
    const id = state.sessionId;
    const staged = id ? state.inboxRetrieved?.[id] : undefined;
    if (
      !id ||
      !staged ||
      !this.deps.editableComposer() ||
      state.composer.length ||
      state.composerImages.length ||
      state.imageIntakePending ||
      !inboxInputEditable(staged.input)
    )
      return;
    this.deps.clearComposer();
    const remaining = { ...this.deps.getState().inboxRetrieved };
    delete remaining[id];
    this.deps.update({
      inboxRetrieved: remaining,
      composerFocusRequest: {
        sessionId: id,
        sequence: (this.deps.getState().composerFocusRequest?.sequence ?? 0) + 1,
      },
      composer: staged.input.parts
        .filter((part) => part.type === "text")
        .map((part) => part.text ?? "")
        .join("\n"),
      composerImages: restoredImages(staged.input.parts, id, this.deps.getApi()),
    });
  }

  async mutateInbox(
    action: Extract<
      AppAction,
      {
        type:
          | "ResumeInboxInput"
          | "TakeInboxInput"
          | "UpdateInboxInput"
          | "RemoveInboxInput";
      }
    >,
  ) {
    const state = this.deps.getState(),
      id = state.sessionId;
    const take = action.type === "TakeInboxInput";
    const resume = action.type === "ResumeInboxInput";
    const method = resume
      ? "inbox.resume"
      : action.type === "RemoveInboxInput" || take
        ? "inbox.remove"
        : "inbox.update";
    const itemId = String(action.itemId),
      inboxId = action.inboxId;
    const key = inboxItemKey(id ?? "", inboxId ?? "", itemId);
    const item = [...state.transcript.queue, ...state.transcript.steer].find(
      (entry) => entry.id === itemId,
    );
    const prior = state.inboxMutations?.[key];
    if (
      !id ||
      state.sessions.find((session) => session.id === id)?.archived ||
      !this.deps.editableComposer() ||
      !hostReadiness(state).ready ||
      !state.capabilities?.methods.includes(method) ||
      state.historyMutationPending ||
      state.retryPending ||
      state.isCreatingSession ||
      state.compactInflight ||
      !inboxId ||
      inboxId !== state.transcript.inboxId ||
      !item ||
      item.inboxId !== inboxId ||
      item.claimed ||
      action.expectedRevision === undefined ||
      !Number.isSafeInteger(action.expectedRevision) ||
      action.expectedRevision !== item.revision ||
      inboxMutationBusy(prior?.status)
    )
      throw Error(t("composer.inbox.stale"));
    const expectedRevision = action.expectedRevision;
    // [!important] Preserve pause and the existing queue/composer designs: only
    // an explicit witnessed resume may claim pending bytes; never copy or resend them.
    if (resume) {
      const oldest = [
        ...state.transcript.queue,
        ...state.transcript.steer,
      ].sort((a, b) => Number(a.id) - Number(b.id))[0];
      if (
        !state.sessions.some((session) => session.id === id) ||
        state.sessionAttachingId ||
        state.inboxPending ||
        item.sessionID !== id ||
        oldest?.id !== itemId ||
        !Number.isSafeInteger(Number(itemId)) ||
        Number(itemId) < 0 ||
        !state.transcript.inboxPaused ||
        state.transcript.inboxActive ||
        state.transcript.sessionStatus !== "idle" ||
        state.retryOperationId ||
        sessionInboxMutationBusy(state.inboxMutations, id)
      )
        throw Error(
          t(
            state.retryOperationId
              ? "composer.inbox.resumeRetry"
              : "composer.inbox.stale",
          ),
        );
    }
    if (
      take &&
      (state.composer.length ||
        state.composerImages.length ||
        state.imageIntakePending ||
        state.inboxRetrieved?.[id ?? ""] ||
        [...this.inboxEdits.values()].some(
          (request) => request.sessionId === id && request.take,
        ) ||
        !item?.input ||
        !inboxInputEditable(item.input))
    )
      throw Error(t("composer.inbox.takeUnavailable"));
    // Idle steer stays on the next turn and still consumes a revision. Refuse
    // it here so a queued row cannot report a force-send that did not happen.
    if (
      !resume &&
      action.mode === "steer" &&
      (!state.transcript.inboxActive || item.mode !== "queue")
    )
      throw Error(t("composer.inbox.forceSendUnavailable"));
    const params = {
      operation_id: crypto.randomUUID(),
      expected_inbox_id: inboxId,
      item_id: Number(itemId),
      expected_revision: expectedRevision,
      ...(!resume && action.input ? { input: action.input } : {}),
      ...(!resume && action.mode ? { mode: action.mode } : {}),
    };
    const cycle = this.deps.getLifecycle(),
      route = this.deps.getComposerRoute();
    this.inboxEdits.set(params.operation_id, {
      key,
      sessionId: id,
      inboxId,
      method,
      route,
      expectedRevision,
      take,
      epoch: this.deps.getDraftEpoch(),
    });
    const setStatus = (status: string, error?: string) =>
      this.deps.update({
        inboxMutations: {
          ...this.deps.getState().inboxMutations,
          [key]: {
            operationId: params.operation_id,
            status,
            error,
            expectedRevision,
          },
        },
      });
    setStatus("pending");
    const current = () =>
      cycle === this.deps.getLifecycle() &&
      route === this.deps.getComposerRoute() &&
      id === this.deps.getState().sessionId;
    try {
      if (!resume && action.input) {
        const input = await uploadInputImages(
          this.deps.getApi(),
          id,
          action.input,
          state.capabilities?.limits ?? {},
          current,
        );
        if (!input || !current()) {
          this.inboxEdits.delete(params.operation_id);
          return;
        }
        const transformed = await this.deps
          .getPlugins()
          .preprocess(input as PluginInput, params.operation_id, id, current);
        if (!transformed || !current()) {
          this.inboxEdits.delete(params.operation_id);
          setStatus("cancelled");
          return;
        }
        params.input = transformed;
      }
      const receipt = await this.deps.call<NativeOperation>(method, params, id);
      if (cycle !== this.deps.getLifecycle()) return;
      this.reconcileSubmission(receipt);
    } catch (error) {
      if (
        cycle !== this.deps.getLifecycle() ||
        !this.inboxEdits.has(params.operation_id)
      )
        return;
      if (error instanceof CommandError && error.outcomeUnknown) {
        setStatus("unknown", t("composer.inbox.mutationUnknown"));
        if (current()) this.deps.toast(t("composer.inbox.mutationUnknown"), "error");
        await this.observeInboxEdit(params.operation_id);
        return;
      }
      this.deps.getPlugins().forget(params.operation_id);
      this.inboxEdits.delete(params.operation_id);
      const message = t("composer.inbox.mutationFailed", {
        reason: error instanceof Error ? error.message : String(error),
      });
      setStatus("failed", message);
      if (current()) this.deps.toast(message, "error");
    }
  }

  async submitInbox(mode: "queue" | "steer", onAdmitted?: () => void) {
    const state = this.deps.getState();
    const id = state.sessionId;
    const method = mode === "queue" ? "turn.queue" : "turn.steer";
    const selected = state.sessions.find((item) => item.id === id);
    if (
      !id ||
      !this.deps.editableComposer() ||
      state.sessionTransportRecovery ||
      state.agentInitRetryRequired ||
      selected?.archived ||
      !state.capabilities?.methods.includes(method) ||
      this.inboxRequests.has(id) ||
      state.isCreatingSession ||
      state.modelSelectionPending ||
      state.modeSelectionPending ||
      state.imageIntakePending ||
      state.historyMutationPending ||
      state.inboxPending ||
      state.retryPending ||
      state.compactInflight
    )
      throw Error(t("composer.inbox.unavailable"));
    if (!hostReadiness(state).ready) {
      this.deps.update({
        popup: {
          type: "remoteConnect",
          projectId: hostReadiness(this.deps.getState()).projectId ?? "",
        },
      });
      throw Error(t("host.readiness.unavailable"));
    }
    const text = state.composer;
    let images = [...state.composerImages];
    if (!text.trim() && !images.length) return;
    if (images.length && state.capabilities?.features.image_data !== true)
      throw Error(t("composer.images.unsupported"));
    if (
      parseComposerSlashBatch(
        text,
        images.length > 0,
        state.composerSlashChips,
        state.slashCatalog,
      ).kind !== "none"
    )
      throw Error(t("composer.inbox.unavailable"));
    const ownerIdAtStart = this.currentOwner(state);
    const wireTextAtStart = expandComposerSecretTokens(text, ownerIdAtStart, id, false);
    const limits = state.capabilities?.limits;
    if (
      advertisedFrameBytes(limits?.max_frame_bytes) === undefined &&
      !turnFitsBudget(wireTextAtStart, images, limits?.command_bytes ?? 1024 * 1024)
    )
      throw Error(t("composer.images.tooLarge"));
    const operationId = crypto.randomUUID();
    const cycle = this.deps.getLifecycle();
    const route = this.deps.getComposerRoute();
    const admission: InputAdmission = {
      operationId,
      method,
      onAdmitted: mode === "steer" ? onAdmitted : undefined,
      text,
      imageIds: images.map((image) => image.id),
      epoch: this.deps.getDraftEpoch(),
      route,
    };
    this.inboxRequests.set(id, admission);
    this.deps.update({ inboxPending: true });
    const current = () =>
      cycle === this.deps.getLifecycle() &&
      route === this.deps.getComposerRoute() &&
      !this.deps.getState().agentInitRetryRequired &&
      id === this.deps.getState().sessionId;
    try {
      const prepared = await uploadDraftImages(
        this.deps.getApi(),
        id,
        images,
        state.capabilities?.limits ?? {},
        () => {
          const latest = this.deps.getState();
          return (
            current() &&
            latest.composer === text &&
            latest.composerImages.length === images.length &&
            latest.composerImages.every(
              (image, index) => image.id === images[index].id,
            )
          );
        },
      );
      const latestBeforePreprocess = this.deps.getState();
      if (
        !prepared ||
        !current() ||
        latestBeforePreprocess.composer !== text ||
        latestBeforePreprocess.composerImages.length !== images.length ||
        !latestBeforePreprocess.composerImages.every(
          (image, index) => image.id === images[index].id,
        )
      ) {
        if (this.inboxRequests.get(id)?.operationId === operationId)
          this.inboxRequests.delete(id);
        this.deps.update({
          inboxPending: this.inboxRequests.has(
            this.deps.getState().sessionId ?? "",
          ),
        });
        return;
      }
      images = prepared;
      const ownerId = this.currentOwner();
      const wireText = expandComposerSecretTokens(text, ownerId, id, false);
      const input = await this.deps.getPlugins().preprocess(
        { parts: draftParts(wireText, images) },
        operationId,
        id,
        () => {
          const latest = this.deps.getState();
          return (
            current() &&
            latest.composer === text &&
            sameImageIds(
              latest.composerImages,
              images.map((image) => image.id),
            )
          );
        },
      );
      if (!input || !current()) {
        this.inboxRequests.delete(id);
        this.deps.update({
          inboxPending: this.inboxRequests.has(
            this.deps.getState().sessionId ?? "",
          ),
        });
        return;
      }
      this.deps.reconcileImageFallbacks(id, operationId, images, input.parts);
      const sealedVaultDelta = await this.prepareSealedVaultDelta(id, wireText, false);
      if (sealedVaultDelta) {
        const latestAfterUnlock = this.deps.getState();
        if (
          !current() ||
          latestAfterUnlock.composer !== text ||
          !sameImageIds(
            latestAfterUnlock.composerImages,
            images.map((image) => image.id),
          )
        ) {
          this.deps.getPlugins().forget(operationId);
          this.deps.retireImageFallbacks(operationId);
          if (this.inboxRequests.get(id)?.operationId === operationId)
            this.inboxRequests.delete(id);
          this.deps.update({
            inboxPending: this.inboxRequests.has(
              this.deps.getState().sessionId ?? "",
            ),
          });
          return;
        }
      }
      await this.awaitAdmission(admission, id, {
        input,
        ...(sealedVaultDelta ? { sealed_vault_delta: sealedVaultDelta } : {}),
      });
    } catch (error) {
      if (cycle !== this.deps.getLifecycle()) return;
      if (
        !admission.status &&
        error instanceof CommandError &&
        error.outcomeUnknown
      ) {
        if (current()) this.deps.toast(t("composer.inbox.unknown"), "error");
        // Observe the same identity once. Neither disconnect nor missing receipt
        // permits replaying an inbox mutation or constructing local queue state.
        try {
          await this.awaitAdmission(admission, id);
        } catch {
          /* A later terminal receipt resolves uncertain admission. */
        }
      } else if (!admission.status) {
        this.deps.getPlugins().forget(operationId);
        this.deps.retireImageFallbacks(operationId);
        if (this.inboxRequests.get(id)?.operationId === operationId)
          this.inboxRequests.delete(id);
        if (current()) {
          this.deps.update({ inboxPending: false });
          const reason = error instanceof Error ? error.message : String(error);
          this.deps.toast(t("composer.inbox.failed", { reason }), "error");
        }
      }
    }
    if (current() && admission.status === "completed")
      return { status: "completed" as const, sessionId: id };
  }

  async submit(onAdmitted?: () => void) {
    if (this.waitingSubmit) return;
    const state = this.deps.getState();
    if (
      state.modelSelectionPending ||
      state.modeSelectionPending ||
      state.imageIntakePending ||
      state.historyMutationPending ||
      state.retryPending ||
      state.inboxPending
    )
      throw Error(t("composer.mode.unavailable"));
    if (!this.deps.editableComposer() || state.sessionAttachingId)
      throw Error(t("composer.mode.unavailable"));
    if (state.agentInitRetryRequired) throw Error(t("sessionRecovery.initNotice"));
    if (state.sessionTransportRecovery)
      throw new CommandError("disconnected", t("session.transport.notSent"), true);
    const batch = parseComposerSlashBatch(
      state.composer,
      state.composerImages.length > 0,
      state.composerSlashChips,
      state.slashCatalog,
    );
    if (batch.kind === "unknown")
      throw Error(t("composer.slash.unknown", { name: batch.name }));
    if (batch.kind === "unsupported_batch")
      throw Error(t("composer.slash.unsupportedBatch", { name: batch.name }));
    if (batch.kind === "server_compact") {
      if (state.composerImages.length) throw Error(t("composer.slash.images"));
      return this.deps.compact(batch.instruction, state.composer);
    }
    if (batch.kind === "agent_batch") {
      return await this.submitSlashBatch(batch);
    }
    if (
      (!state.composer.trim() && !state.composerImages.length) ||
      state.isCreatingSession
    )
      return;
    if (state.compactInflight) throw Error(t("composer.compact.unavailable"));
    const stopping = this.deps.getInterruptFence();
    // Capture the Send intent before yielding. A navigation, draft edit or
    // authority change cancels this continuation; it never submits a new draft.
    if (stopping && stopping.sessionId === state.sessionId) {
      const intent = {
        session: state.sessionId,
        cycle: this.deps.getLifecycle(),
        route: this.deps.getComposerRoute(),
        epoch: this.deps.getDraftEpoch(),
        text: state.composer,
        images: [...state.composerImages],
      };
      this.waitingSubmit = true;
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        const settled = await Promise.race([
          stopping.settled.then(() => true),
          new Promise<false>((resolve) => {
            timer = setTimeout(() => resolve(false), 10_000);
          }),
        ]);
        const latestAfterStop = this.deps.getState();
        if (
          intent.session !== latestAfterStop.sessionId ||
          intent.cycle !== this.deps.getLifecycle() ||
          intent.route !== this.deps.getComposerRoute() ||
          intent.epoch !== this.deps.getDraftEpoch() ||
          intent.text !== latestAfterStop.composer ||
          !sameImageIds(
            latestAfterStop.composerImages,
            intent.images.map((image) => image.id),
          )
        )
          return;
        if (
          !settled ||
          this.deps.getInterruptFence() === stopping ||
          latestAfterStop.transcript.sessionStatus === "busy"
        ) {
          this.deps.toast(t("composer.stopPending"));
          return;
        }
      } finally {
        clearTimeout(timer);
        this.waitingSubmit = false;
      }
    }
    const latestState = this.deps.getState();
    const cycle = this.deps.getLifecycle();
    const host = hostReadiness(latestState);
    if (!host.ready) {
      this.deps.update({
        popup: {
          type: "remoteConnect",
          projectId: host.projectId ?? "",
        },
      });
      throw Error(t("host.readiness.unavailable"));
    }
    const text = latestState.composer;
    let images = [...latestState.composerImages];
    const epoch = this.deps.getDraftEpoch();
    let route = this.deps.getComposerRoute();
    const explicitModel = latestState.draftModel
      ? {
          provider_id: latestState.draftModel.providerId,
          model: latestState.draftModel.id,
          variant: latestState.draftModel.variant ?? null,
        }
      : null;
    const agentName = latestState.draftAgent,
      modeName = latestState.draftMode;
    const selectedAgent = latestState.sessionId
      ? undefined
      : this.deps.draftAgentRow(agentName);
    const hasMode = (agent?: AgentInfo) =>
      agent?.modes.some(
        (mode) => mode.name === modeName && mode.role !== "sub_agent",
      );
    if (!latestState.sessionId && !hasMode(selectedAgent))
      throw Error(t("composer.mode.empty"));
    const limits = latestState.capabilities?.limits;
    const opId = crypto.randomUUID();
    let id = latestState.sessionId;
    const createdFromDraft = !id;
    const ownerIdAtStart = this.currentOwner(latestState);
    const initialWireText = expandComposerSecretTokens(
      text,
      ownerIdAtStart,
      id,
      createdFromDraft,
    );
    if (
      advertisedFrameBytes(limits?.max_frame_bytes) === undefined &&
      !turnFitsBudget(initialWireText, images, limits?.command_bytes ?? 1024 * 1024)
    )
      throw Error(t("composer.images.tooLarge"));
    let admission: InputAdmission | undefined;
    const accepted = () =>
      id &&
      admission?.status === "completed" &&
      cycle === this.deps.getLifecycle() &&
      route === this.deps.getComposerRoute() &&
      id === this.deps.getState().sessionId
        ? { status: "completed" as const, sessionId: id }
        : undefined;

    // Preview is independent of draft object URLs; failed admission keeps the draft.
    const initialAttachments = this.deps.captureImageFallbacks(
      id || "draft",
      opId,
      images,
    );
    const optimisticBlock = {
      ...createBlock(
        id || "draft",
        `user-optimistic-${opId}`,
        "text",
        "text",
        "user",
      ),
      payload: {
        text: initialWireText,
        mime: "text/markdown",
        formatHint: "markdown",
        attachments: initialAttachments,
        structured: null,
        content: [],
        outputPaths: [],
        providerMetadata: null,
      },
      temporary: true,
      submissionStatus: "submitting" as const,
      operationId: opId,
      stream: "complete",
    };

    this.deps.update({
      ...(!id ? {
        pendingSessionCreation: {
          visibleSessionIds: new Set(latestState.sessions.map((session) => session.id)),
          workspace: {
            kind: latestState.draftWorkspace.kind,
            projectId: this.deps.getDraftFlavor() ? undefined : latestState.draftWorkspace.projectId,
          },
        },
        page: "conversation",
        viewMode: "chat",
        sessionPluginTab: null,
        pluginId: null,
      } : {}),
      isCreatingSession: true,
      transcript: {
        ...latestState.transcript,
        blocks: [...latestState.transcript.blocks, optimisticBlock],
        stickToBottom: true,
      },
    });

    try {
      if (!id) {
        const flavor = this.deps.getDraftFlavor();
        const browser = !!flavor;
        const project = browser ? null : latestState.draftWorkspace.projectId;
        const conversationId = browser
          ? this.deps.ensureDraftConversationId()
          : null;
        if (conversationId) {
          await this.deps.connectBrowserConversation(conversationId, true);
        } else if (!project) throw Error(t("browserHost.projectRequired"));
        const afterBrowserConnect = this.deps.getState();
        if (
          cycle !== this.deps.getLifecycle() ||
          route !== this.deps.getComposerRoute() ||
          epoch !== this.deps.getDraftEpoch() ||
          afterBrowserConnect.sessionId !== null ||
          flavor !== this.deps.getDraftFlavor() ||
          (browser && conversationId !== this.deps.getDraftConversationId()) ||
          project !==
            (this.deps.getDraftFlavor()
              ? null
              : afterBrowserConnect.draftWorkspace.projectId)
        ) {
          this.deps.retireImageFallbacks(opId);
          return;
        }
        const currentAgent = this.deps.draftAgentRow(agentName);
        if (!hostReadiness(afterBrowserConnect).ready)
          throw Error(t("host.readiness.unavailable"));
        if (
          !hasMode(currentAgent) ||
          currentAgent?.component !== selectedAgent?.component
        )
          throw Error(t("composer.mode.empty"));
        const component = selectedAgent?.component;
        if (typeof component !== "string" || !component)
          throw Error(t("error.host.catalogNotReady"));
        const creationId = crypto.randomUUID();
        this.deps.update({ pendingSessionCreation: {
          ...afterBrowserConnect.pendingSessionCreation!, operationId: creationId,
          conversationId: conversationId ?? undefined,
        } });
        const currentCreation = () =>
          cycle === this.deps.getLifecycle() &&
          route === this.deps.getComposerRoute() &&
          epoch === this.deps.getDraftEpoch() &&
          this.deps.getState().pendingSessionCreation?.operationId === creationId;
        let session: NativeSession | undefined;
        let creationFailure: CommandError | undefined;
        try {
          session = await this.deps.call<NativeSession>("session.create", {
            project_id: project,
            ...(browser ? { conversation_id: conversationId } : {}),
            client_tools: this.deps.toolDefinitions(),
            component,
            agent: agentName,
            mode: modeName,
            ...(explicitModel ? { model_selection: explicitModel } : {}),
            operation_id: creationId,
          }).catch((error) => {
            if (!(error instanceof CommandError) || !error.outcomeUnknown) throw error;
            if (currentCreation()) return this.observeCreation(creationId, currentCreation);
            return undefined;
          });
        } catch (error) {
          if (!currentCreation()) {
            // A pre-admission rejection has no stored receipt to read later.
            if (cycle === this.deps.getLifecycle() && error instanceof CommandError && !error.outcomeUnknown) {
              const { savedCreations } = this.deps.getState();
              const persisted = error.details?.creation_session_id;
              this.deps.update({ savedCreations: savedCreations.map((entry) =>
                entry.operationId !== creationId ? entry : {
                  ...entry, reason: failureText(error), rejected: !persisted,
                  persistedSessionId: typeof persisted === "string" && (!conversationId || persisted === conversationId)
                    ? persisted : undefined,
                }) });
            }
            this.deps.retireImageFallbacks(opId);
            return;
          }
          throw error;
        }
        if (!currentCreation() || (!session && !creationFailure)) {
          this.deps.retireImageFallbacks(opId);
          return;
        }
        if (session) {
          id = session.id;
          this.deps.upsert(session);
        }
        if (!id) throw Error(t("error.session.createRejected"));
        promoteDraftPendingSecrets(ownerIdAtStart, id);
        this.deps.promoteImageFallbacks(id, opId);
        this.deps.update({
          pendingSessionCreation: null,
          sessions: [...this.deps.getState().sessions],
        });
        const attachment = this.deps.getAttaching() + 1;
        try {
          await this.deps.attach(id, true, false, !creationFailure, !creationFailure);
          if (creationFailure) throw creationFailure;
        } finally {
          // Attachment commits a new composer route before runtime activation.
          // A rejected activation still belongs to this draft; navigation does not.
          if (
            cycle === this.deps.getLifecycle() &&
            epoch === this.deps.getDraftEpoch() &&
            id === this.deps.getState().sessionId &&
            attachment === this.deps.getAttaching()
          )
            route = this.deps.getComposerRoute();
        }
      } else {
        const opening = this.deps.openObservedCreation(id);
        if (opening) await opening;
      }
      if (
        cycle !== this.deps.getLifecycle() ||
        route !== this.deps.getComposerRoute() ||
        id !== this.deps.getState().sessionId ||
        epoch !== this.deps.getDraftEpoch()
      ) {
        this.deps.retireImageFallbacks(opId);
        return;
      }
      const prepared = await uploadDraftImages(
        this.deps.getApi(),
        id,
        images,
        this.deps.getState().capabilities?.limits ?? {},
        () => {
          const cur = this.deps.getState();
          return (
            cycle === this.deps.getLifecycle() &&
            route === this.deps.getComposerRoute() &&
            id === cur.sessionId &&
            epoch === this.deps.getDraftEpoch() &&
            cur.composer === text &&
            cur.composerImages.length === images.length &&
            cur.composerImages.every(
              (image, index) => image.id === images[index].id,
            )
          );
        },
      );
      const afterUpload = this.deps.getState();
      if (
        !prepared ||
        cycle !== this.deps.getLifecycle() ||
        route !== this.deps.getComposerRoute() ||
        id !== afterUpload.sessionId ||
        epoch !== this.deps.getDraftEpoch() ||
        afterUpload.composer !== text ||
        afterUpload.composerImages.length !== images.length ||
        !afterUpload.composerImages.every(
          (image, index) => image.id === images[index].id,
        )
      ) {
        if (
          cycle === this.deps.getLifecycle() &&
          route === this.deps.getComposerRoute() &&
          id === afterUpload.sessionId
        )
          this.deps.update({
            isCreatingSession: false,
            transcript: {
              ...afterUpload.transcript,
              blocks: afterUpload.transcript.blocks.filter(
                (block) => block.operationId !== opId,
              ),
            },
          });
        this.deps.retireImageFallbacks(opId);
        return;
      }
      images = prepared;
      const wireOwnerId = this.currentOwner();
      const wireText = expandComposerSecretTokens(
        text,
        wireOwnerId,
        id,
        createdFromDraft,
      );
      const input = await this.deps.getPlugins().preprocess(
        { parts: draftParts(wireText, images) },
        opId,
        id,
        () => {
          const cur = this.deps.getState();
          return (
            cycle === this.deps.getLifecycle() &&
            route === this.deps.getComposerRoute() &&
            epoch === this.deps.getDraftEpoch() &&
            id === cur.sessionId &&
            cur.composer === text &&
            sameImageIds(
              cur.composerImages,
              images.map((image) => image.id),
            )
          );
        },
      );
      if (!input) {
        const cur = this.deps.getState();
        if (
          cycle === this.deps.getLifecycle() &&
          route === this.deps.getComposerRoute() &&
          id === cur.sessionId
        )
          this.deps.update({
            transcript: {
              ...cur.transcript,
              blocks: cur.transcript.blocks.filter(
                (block) => block.operationId !== opId,
              ),
            },
          });
        this.deps.retireImageFallbacks(opId);
        return;
      }
      const reconciledAttachments = this.deps.reconcileImageFallbacks(
        id,
        opId,
        images,
        input.parts,
      );
      const curBeforeQueue = this.deps.getState();
      if (id === curBeforeQueue.sessionId && curBeforeQueue.agentInitRetryRequired)
        throw Error(t("sessionRecovery.initNotice"));
      if (
        cycle === this.deps.getLifecycle() &&
        route === this.deps.getComposerRoute() &&
        id === curBeforeQueue.sessionId
      ) {
        this.deps.update({
          transcript: {
            ...curBeforeQueue.transcript,
            blocks: curBeforeQueue.transcript.blocks.map((block) =>
              block.temporary &&
              block.role === "user" &&
              isDirectUserSource(block.payload.source) &&
              block.operationId === opId
                ? {
                    ...block,
                    payload: {
                      ...block.payload,
                      attachments: reconciledAttachments,
                    },
                  }
                : block,
            ),
          },
        });
      }
      admission = {
        operationId: opId,
        method: "turn.queue",
        onAdmitted,
        text,
        imageIds: images.map((image) => image.id),
        epoch,
        route,
      };
      const sealedVaultDelta = await this.prepareSealedVaultDelta(
        id,
        wireText,
        createdFromDraft,
      );
      if (sealedVaultDelta) {
        const curAfterUnlock = this.deps.getState();
        if (
          cycle !== this.deps.getLifecycle() ||
          route !== this.deps.getComposerRoute() ||
          epoch !== this.deps.getDraftEpoch() ||
          id !== curAfterUnlock.sessionId ||
          curAfterUnlock.composer !== text ||
          !sameImageIds(
            curAfterUnlock.composerImages,
            images.map((image) => image.id),
          )
        ) {
          if (
            cycle === this.deps.getLifecycle() &&
            route === this.deps.getComposerRoute() &&
            id === curAfterUnlock.sessionId
          ) {
            this.deps.update({
              isCreatingSession: false,
              transcript: {
                ...curAfterUnlock.transcript,
                blocks: curAfterUnlock.transcript.blocks.filter(
                  (block) => block.operationId !== opId,
                ),
              },
            });
          }
          this.deps.getPlugins().forget(opId);
          this.deps.retireImageFallbacks(opId);
          return;
        }
      }
      this.unknownSubmissions.set(id, admission);
      await this.awaitAdmission(admission, id, {
        input,
        activate_if_idle: true,
        ...(sealedVaultDelta ? { sealed_vault_delta: sealedVaultDelta } : {}),
      });
      if (cycle !== this.deps.getLifecycle()) return;
      if (admission.status) return accepted();
      throw new CommandError(
        "outcome_unknown",
        "Awaiting terminal input admission receipt",
        true,
        true,
      );
    } catch (error) {
      // A terminal observation may coincide with a lost command result.
      if (admission?.status) {
        traceEvent("input.admission", {
          sessionId: id ?? undefined,
          operationId: opId,
          outcome: admission.status === "completed" ? "succeeded" : "failed",
          code: admission.status,
        });
        return accepted();
      }
      if (
        admission &&
        id &&
        error instanceof CommandError &&
        error.outcomeUnknown &&
        cycle === this.deps.getLifecycle()
      ) {
        if (
          route === this.deps.getComposerRoute() &&
          id === this.deps.getState().sessionId
        ) {
          const cur = this.deps.getState();
          this.deps.update({
            isCreatingSession: true,
            transcript: {
              ...cur.transcript,
              blocks: cur.transcript.blocks.map((block) =>
                block.temporary &&
                block.role === "user" &&
                isDirectUserSource(block.payload.source) &&
                block.operationId === opId
                  ? { ...block, submissionStatus: "unknown" as const }
                  : block,
              ),
            },
          });
          this.deps.toast(t("composer.submit.unknown"), "error");
        }
        try {
          await this.awaitAdmission(admission, id);
        } catch {
          /* Missing/unknown receipt is not evidence of failed admission. */
        }
        return accepted();
      }
      this.deps.getPlugins().forget(opId);
      this.deps.retireImageFallbacks(opId);
      if (id && this.unknownSubmissions.get(id)?.operationId === opId)
        this.unknownSubmissions.delete(id);
      let feedbackPublished = false;
      const curForErr = this.deps.getState();
      if (
        cycle === this.deps.getLifecycle() &&
        route === this.deps.getComposerRoute() &&
        epoch === this.deps.getDraftEpoch() &&
        (id === curForErr.sessionId || (!id && !curForErr.sessionId))
      ) {
        const reason =
          error instanceof CommandError
            ? failureText(error)
            : error instanceof Error
              ? error.message
              : String(error);
        // A rejected command is not a failed model response. Only a terminal
        // operation receipt can create retryable conversation feedback.
        this.deps.update({
          ...(!id ? { pendingSessionCreation: null, page: "home" } : {}),
          isCreatingSession: false,
          transcript: {
            ...curForErr.transcript,
            blocks: curForErr.transcript.blocks.filter(
              (block) =>
                !(
                  block.temporary &&
                  block.role === "user" &&
                  isDirectUserSource(block.payload.source) &&
                  block.operationId === opId
                ),
            ),
          },
        });
        this.deps.toast(t("composer.submit.failed", { reason }), "error");
        feedbackPublished = true;
      }
      // The active-route rejection was already reported with its error severity;
      // dispatch's generic catch must not immediately replace that feedback.
      if (!feedbackPublished) throw error;
    } finally {
      if (
        cycle === this.deps.getLifecycle() &&
        route === this.deps.getComposerRoute()
      )
        this.deps.update({
          isCreatingSession: !!this.deps.getState().pendingSessionCreation || (!!id && this.unknownSubmissions.has(id)),
        });
    }
  }

  private async submitSlashBatch(
    batch: Extract<ComposerSlashBatch, { kind: "agent_batch" }>,
  ) {
    const state = this.deps.getState();
    const id = state.sessionId;
    if (!id) throw Error(t("composer.slash.sessionRequired"));
    const sessionBusy =
      !state.transcript.interrupting &&
      (state.transcript.sessionStatus === "busy" ||
        (state.transcript.blocks ?? []).some(
          (block) => String(block.stream ?? "").toLowerCase() === "streaming",
        ));
    if (sessionBusy && !batch.allowWhileBusy)
      throw Error(t("composer.slash.busyUnavailable"));
    if (!hostReadiness(state).ready) {
      this.deps.update({
        popup: {
          type: "remoteConnect",
          projectId: hostReadiness(this.deps.getState()).projectId ?? "",
        },
      });
      throw Error(t("host.readiness.unavailable"));
    }
    const text = state.composer;
    const chips = [...state.composerSlashChips];
    let images = [...state.composerImages];
    const hasUserInput =
      batch.trailingText.trim().length > 0 || images.length > 0;
    if (images.length && state.capabilities?.features.image_data !== true)
      throw Error(t("composer.images.unsupported"));
    const limits = state.capabilities?.limits;
    const ownerIdAtStart = this.currentOwner(state);
    const wireTrailing = expandComposerSecretTokens(
      batch.trailingText,
      ownerIdAtStart,
      id,
      false,
    );
    const wireCommands = batch.commands.map((cmd) => ({
      ...cmd,
      raw_args: expandComposerSecretTokens(cmd.raw_args ?? "", ownerIdAtStart, id, false),
    }));
    if (
      hasUserInput &&
      advertisedFrameBytes(limits?.max_frame_bytes) === undefined &&
      !turnFitsBudget(
        wireTrailing,
        images,
        limits?.command_bytes ?? 1024 * 1024,
      )
    )
      throw Error(t("composer.images.tooLarge"));

    const cycle = this.deps.getLifecycle();
    const route = this.deps.getComposerRoute();
    const epoch = this.deps.getDraftEpoch();
    const opId = crypto.randomUUID();
    const stillSameDraft = () => {
      const cur = this.deps.getState();
      return (
        cycle === this.deps.getLifecycle() &&
        route === this.deps.getComposerRoute() &&
        epoch === this.deps.getDraftEpoch() &&
        id === cur.sessionId &&
        cur.composer === text &&
        cur.composerSlashChips.length === chips.length &&
        cur.composerSlashChips.every(
          (chip, index) =>
            chip.command === chips[index].command &&
            (chip.raw_args ?? "") === (chips[index].raw_args ?? ""),
        ) &&
        sameImageIds(
          cur.composerImages,
          images.map((image) => image.id),
        )
      );
    };

    let userInput: { parts: ReturnType<typeof draftParts> } | undefined;
    if (hasUserInput) {
      const prepared = await uploadDraftImages(
        this.deps.getApi(),
        id,
        images,
        limits ?? {},
        stillSameDraft,
      );
      if (!prepared || !stillSameDraft()) return;
      images = prepared;
      userInput = { parts: draftParts(wireTrailing, images) };
    }

    const sealedVaultDelta = await this.prepareSealedVaultDelta(
      id,
      [wireTrailing, ...wireCommands.map((cmd) => cmd.raw_args ?? "")].join("\n"),
    );
    if (sealedVaultDelta && !stillSameDraft()) return;
    const receipt = await this.deps.call<NativeOperation>(
      "session.slash",
      {
        operation_id: opId,
        commands: wireCommands,
        ...(userInput ? { user_input: userInput } : {}),
        ...(sealedVaultDelta ? { sealed_vault_delta: sealedVaultDelta } : {}),
      },
      id,
    );
    if (stillSameDraft()) this.deps.clearComposer();
    if (receipt && typeof receipt.id === "string") {
      if (receipt.status === "accepted" || receipt.status === "running") {
        const cur = this.deps.getState();
        if (cur.sessionId === id) {
          observeTurnLifecycle(cur.transcript, id, receipt);
          const ops = new Set(cur.transcript.pendingSlashOps ?? []);
          ops.add(receipt.id);
          cur.transcript.pendingSlashOps = [...ops];
          cur.transcript.slashPending = true;
          this.deps.update({ transcript: { ...cur.transcript } });
        }
      }
      this.reconcileSubmission(receipt);
    }
    return receipt;
  }

  private currentOwner(state = this.deps.getState()): string | undefined {
    return state.authSession?.authenticated
      ? state.authSession.principal?.owner
      : undefined;
  }

  private async prepareSealedVaultDelta(
    sessionId: string,
    draftText: string,
    allowDraftFallback = false,
  ): Promise<string | undefined> {
    const state = this.deps.getState();
    const delta = await buildSealedVaultDeltaForText({
      apiBase: state.apiBase,
      ownerId: this.currentOwner(state),
      sessionId,
      draftText,
      allowDraftFallback,
    });
    if (delta) await this.deps.getApi().awaitSessionVaultUnlock(sessionId);
    return delta;
  }
}
