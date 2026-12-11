import { CommandError, type ApiClient } from "../../client/api";
import { advertisedFrameBytes } from "../../client/socket/application-frames";
import { failureText } from "../../client/failure";
import { isDirectUserSource } from "../../client/input-source";
import { createBlock, projectRetryReceipt } from "../../client/projector";
import { traceEvent } from "../../client/trace";
import type {
  AgentInfo,
  AppAction,
  AppState,
  BlockAttachment,
  ComposerImage,
  ConversationHostFlavor,
  NativeOperation,
  NativePart,
  NativeSession,
  Transcript,
} from "../../client/types";
import { t } from "../../i18n";
import type { ClientPlugins, PluginInput } from "../client-plugins";
import { draftParts, parseSlash, turnFitsBudget } from "../composer-draft";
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

function sameImageIds(images: { id: string }[], ids: string[]) {
  return (
    images.length === ids.length &&
    images.every((image, index) => image.id === ids[index])
  );
}

export interface InboxAndSubmissionDeps {
  getState: () => AppState;
  update: (value: Partial<AppState>) => void;
  getApi: () => ApiClient;
  getPlugins: () => ClientPlugins;
  getLifecycle: () => number;
  getAttaching: () => number;
  getComposerRoute: () => number;
  getDraftEpoch: () => number;
  setTranscriptDirect: (transcript: Transcript) => void;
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
  getDraftFlavor: () => ConversationHostFlavor | undefined;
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
  private unknownSubmissions = new Map<
    string,
    {
      operationId: string;
      text: string;
      imageIds: string[];
      epoch: number;
      route: number;
      status?: NativeOperation["status"];
    }
  >();
  private inboxRequests = new Map<
    string,
    {
      operationId: string;
      method: "turn.queue" | "turn.steer";
      text: string;
      imageIds: string[];
      epoch: number;
      route: number;
    }
  >();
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

  private async observeCreation(operationId: string, current: () => boolean) {
    this.deps.toast(t("error.session.createUnknownCheck"));
    while (current()) {
      const receipt = await this.deps.call<NativeOperation>(
        "session.create.operation",
        { operation_id: operationId },
      ).catch(() => undefined);
      if (!current()) return;
      if (receipt?.id === operationId && receipt.method === "session.create") {
        if (receipt.status === "completed") {
          const session = receipt.result as NativeSession | null;
          if (session?.id === receipt.session_id) return session;
        } else if (FAILED_RECEIPT.has(receipt.status)) {
          const result = receipt.result as { error?: { message?: string } } | null;
          throw Error(result?.error?.message || t("error.session.createRejected"));
        }
      }
      await new Promise((resolve) => setTimeout(resolve, 1500));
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

  reconcileSubmission(receipt: NativeOperation) {
    if (!OPEN_RECEIPT.has(receipt.status))
      this.deps.getPlugins().forget(receipt.id);
    const state = this.deps.getState();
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
      this.inboxRequests.delete(receipt.session_id);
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
          this.deps.retireImageFallbacks(receipt.id);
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
      !["turn.submit", "turn.queue"].includes(receipt.method) ||
      receipt.status === "unknown" ||
      (receipt.method === "turn.queue" &&
        ["accepted", "running"].includes(receipt.status))
    )
      return;
    pending.status = receipt.status;
    // Queue completion certifies retention in the inbox, never model completion.
    if (
      receipt.session_id === this.deps.getState().sessionId &&
      receipt.method === "turn.queue" &&
      receipt.status === "completed"
    ) {
      const currentTranscript = this.deps.getState().transcript;
      this.deps.setTranscriptDirect({
        ...currentTranscript,
        blocks: currentTranscript.blocks.map((block) =>
          block.temporary &&
          block.role === "user" &&
          isDirectUserSource(block.payload.source) &&
          block.operationId === receipt.id
            ? { ...block, submissionStatus: "admitted" as const }
            : block,
        ),
      });
    }
    this.unknownSubmissions.delete(receipt.session_id);
    const latestAfter = this.deps.getState();
    if (receipt.session_id !== latestAfter.sessionId) return;
    if (
      ["accepted", "running", "completed"].includes(receipt.status) &&
      pending.epoch === draftEpoch &&
      pending.route === composerRoute &&
      latestAfter.composer === pending.text &&
      sameImageIds(latestAfter.composerImages, pending.imageIds)
    )
      this.deps.clearComposer();
    if (
      FAILED_RECEIPT.has(receipt.status) &&
      pending.route === composerRoute
    ) {
      this.deps.retireImageFallbacks(receipt.id);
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
    void state;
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

  async submitInbox(mode: "queue" | "steer") {
    const state = this.deps.getState();
    const id = state.sessionId;
    const method = mode === "queue" ? "turn.queue" : "turn.steer";
    const selected = state.sessions.find((item) => item.id === id);
    if (
      !id ||
      !this.deps.editableComposer() ||
      state.sessionTransportRecovery ||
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
    if (parseSlash(text)) throw Error(t("composer.inbox.unavailable"));
    const limits = state.capabilities?.limits;
    if (
      advertisedFrameBytes(limits?.max_frame_bytes) === undefined &&
      !turnFitsBudget(text, images, limits?.command_bytes ?? 1024 * 1024)
    )
      throw Error(t("composer.images.tooLarge"));
    const operationId = crypto.randomUUID();
    const cycle = this.deps.getLifecycle();
    const route = this.deps.getComposerRoute();
    this.inboxRequests.set(id, {
      operationId,
      method,
      text,
      imageIds: images.map((image) => image.id),
      epoch: this.deps.getDraftEpoch(),
      route,
    });
    this.deps.update({ inboxPending: true });
    const current = () =>
      cycle === this.deps.getLifecycle() &&
      route === this.deps.getComposerRoute() &&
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
      const input = await this.deps.getPlugins().preprocess(
        { parts: draftParts(text, images) },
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
      const receipt = await this.deps.call<NativeOperation>(
        method,
        {
          operation_id: operationId,
          input,
        },
        id,
      );
      if (cycle !== this.deps.getLifecycle()) return;
      this.reconcileSubmission(receipt);
      if (
        current() &&
        receipt.id === operationId &&
        receipt.session_id === id &&
        receipt.method === method &&
        receipt.status === "completed"
      )
        return { status: "completed" as const, sessionId: id };
    } catch (error) {
      if (cycle !== this.deps.getLifecycle()) return;
      if (error instanceof CommandError && error.outcomeUnknown) {
        if (current()) this.deps.toast(t("composer.inbox.unknown"), "error");
        // Observe the same identity once. Neither disconnect nor missing receipt
        // permits replaying an inbox mutation or constructing local queue state.
        try {
          const receipt = await this.deps.call<NativeOperation>(
            "turn.get",
            { operation_id: operationId },
            id,
          );
          if (cycle !== this.deps.getLifecycle()) return;
          const accepted =
            current() &&
            receipt.id === operationId &&
            receipt.session_id === id &&
            receipt.method === method &&
            receipt.status === "completed";
          this.reconcileSubmission(receipt);
          if (accepted) return { status: "completed" as const, sessionId: id };
        } catch {
          /* A later terminal receipt resolves uncertain admission. */
        }
        return;
      }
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

  async submit() {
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
    if (state.sessionTransportRecovery)
      throw new CommandError("disconnected", t("session.transport.notSent"), true);
    const slash = parseSlash(state.composer);
    if (slash) {
      if (slash.kind === "unknown")
        throw Error(t("composer.slash.unknown", { name: slash.name }));
      if (state.composerImages.length) throw Error(t("composer.slash.images"));
      return this.deps.compact(slash.instruction, state.composer);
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
    if (
      advertisedFrameBytes(limits?.max_frame_bytes) === undefined &&
      !turnFitsBudget(text, images, limits?.command_bytes ?? 1024 * 1024)
    )
      throw Error(t("composer.images.tooLarge"));
    const opId = crypto.randomUUID();
    let id = latestState.sessionId;
    let submitted = false;
    let admission:
      | {
          operationId: string;
          text: string;
          imageIds: string[];
          epoch: number;
          route: number;
          status?: NativeOperation["status"];
        }
      | undefined;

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
        text,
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
        const currentCreation = () =>
          cycle === this.deps.getLifecycle() &&
          route === this.deps.getComposerRoute() &&
          epoch === this.deps.getDraftEpoch() &&
          !!this.deps.getState().pendingSessionCreation;
        let session: NativeSession | undefined;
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
          });
        } catch (error) {
          if (!(error instanceof CommandError) || !error.outcomeUnknown) throw error;
          if (currentCreation())
            session = await this.observeCreation(creationId, currentCreation);
        }
        if (!session || !currentCreation()) {
          this.deps.retireImageFallbacks(opId);
          return;
        }
        id = session.id;
        this.deps.promoteImageFallbacks(id, opId);
        this.deps.upsert(session);
        this.deps.update({
          pendingSessionCreation: null,
          sessions: [...this.deps.getState().sessions],
        });
        const attachment = this.deps.getAttaching() + 1;
        try {
          await this.deps.attach(id, true, false, true);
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
      const input = await this.deps.getPlugins().preprocess(
        { parts: draftParts(text, images) },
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
        text,
        imageIds: images.map((image) => image.id),
        epoch,
        route,
      };
      this.unknownSubmissions.set(id, admission);
      submitted = true;
      const receipt = await this.deps.call<NativeOperation>(
        "turn.queue",
        {
          input,
          operation_id: opId,
          activate_if_idle: true,
        },
        id,
      );
      admission.status = receipt.status;
      if (!OPEN_RECEIPT.has(receipt.status)) this.deps.getPlugins().forget(opId);
      if (FAILED_RECEIPT.has(receipt.status)) {
        this.deps.retireImageFallbacks(opId);
        this.reconcileSubmission(receipt);
        return;
      }
      if (receipt.status !== "completed") {
        admission.status = undefined;
        throw new CommandError(
          "outcome_unknown",
          "Awaiting terminal input admission receipt",
          true,
          true,
        );
      }
      if (this.unknownSubmissions.get(id)?.operationId === opId)
        this.unknownSubmissions.delete(id);
      const afterQueue = this.deps.getState();
      if (
        cycle !== this.deps.getLifecycle() ||
        route !== this.deps.getComposerRoute() ||
        id !== afterQueue.sessionId ||
        epoch !== this.deps.getDraftEpoch()
      )
        return;
      if (
        afterQueue.composer === text &&
        afterQueue.composerImages.length === images.length &&
        afterQueue.composerImages.every(
          (image, index) => image.id === images[index].id,
        )
      )
        this.deps.clearComposer();
      if (
        receipt.id === opId &&
        receipt.session_id === id &&
        receipt.method === "turn.queue"
      ) {
        this.deps.update({
          transcript: {
            ...this.deps.getState().transcript,
            blocks: this.deps.getState().transcript.blocks.map((block) =>
              block.temporary &&
              block.role === "user" &&
              isDirectUserSource(block.payload.source) &&
              block.operationId === opId
                ? { ...block, submissionStatus: "admitted" as const }
                : block,
            ),
          },
        });
        return { status: "completed" as const, sessionId: id };
      }
    } catch (error) {
      // A terminal turn event can arrive before its command result. Losing that
      // result cannot make an already observed durable admission unknown again.
      if (submitted && admission?.status && admission.status !== "unknown") {
        if (id && this.unknownSubmissions.get(id)?.operationId === opId)
          this.unknownSubmissions.delete(id);
        traceEvent("input.admission", {
          sessionId: id ?? undefined,
          operationId: opId,
          outcome: ["accepted", "running", "completed"].includes(
            admission.status,
          )
            ? "succeeded"
            : "failed",
          code: admission.status,
        });
        return;
      }
      if (
        submitted &&
        id &&
        error instanceof CommandError &&
        error.outcomeUnknown &&
        cycle === this.deps.getLifecycle()
      ) {
        if (admission) this.unknownSubmissions.set(id, admission);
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
          const receipt = await this.deps.call<NativeOperation>(
            "turn.get",
            { operation_id: opId },
            id,
          );
          const cur = this.deps.getState();
          const accepted =
            cycle === this.deps.getLifecycle() &&
            route === this.deps.getComposerRoute() &&
            id === cur.sessionId &&
            receipt.id === opId &&
            receipt.session_id === id &&
            receipt.method === "turn.queue" &&
            receipt.status === "completed";
          if (cycle === this.deps.getLifecycle())
            this.reconcileSubmission(receipt);
          if (accepted) return { status: "completed" as const, sessionId: id };
        } catch {
          /* Missing/unknown receipt is not evidence of failed admission. */
        }
        return;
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
          isCreatingSession: !!id && this.unknownSubmissions.has(id),
        });
    }
  }
}
