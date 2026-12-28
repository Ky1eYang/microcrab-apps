import { CommandError, type ApiClient, type HostLifecycleTrigger } from "../../client/api";
import { diagnosticMessage, reportDiagnostic } from "../../client/diagnostics";
import { hostPreferenceScope } from "../../client/host-locators";
import { isDirectUserSource } from "../../client/input-source";
import { savePreference } from "../../client/storage";
import {
  normalizeAccentPreset,
  normalizeThemePreference,
} from "../../client/theme";
import type {
  AgentInfo,
  AppAction,
  AppState,
  BrowserHostFlavor,
  NativeModelCatalog,
  NativeOperation,
  NativeProject,
  NativeSession,
  NativeSnapshot,
  NativeSubscription,
  PolicySnapshot,
  SessionPluginTab,
  SessionViewMode,
} from "../../client/types";
import type { SettingsSnapshot } from "../../client/settings";
import { normalizeLocalePreference, syncLocaleFromPreference, t } from "../../i18n";
import type { ClientPlugins } from "../client-plugins";
import { hostReadiness } from "../host-readiness";
import { historicalImages } from "../image-attachments";
import { modelChoices, selectedModel } from "../model";

export interface SecondaryDispatchContext {
  getState: () => AppState;
  update: (value: Partial<AppState>) => void;
  getApi: () => ApiClient;
  getPlugins: () => ClientPlugins;
  getLifecycle: () => number;
  getAttaching: () => number;
  getComposerRoute: () => number;
  getDraftEpoch: () => number;
  bumpCatalogRead: () => number;
  getCatalogRead: () => number;
  getSubscription: () => NativeSubscription | null;
  supports: (method: string) => boolean;
  editableComposer: () => boolean;
  clearComposer: () => void;
  toast: (text: string, kind?: string) => void;
  call: <T = any>(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
  ) => Promise<T>;
  snapshot: (snapshot: NativeSnapshot) => void;
  upsert: (session: NativeSession) => void;
  attach: (sessionId: string) => Promise<void>;
  reloadHistory: (sessionId: string) => Promise<void>;
  newChat: (activateBrowser?: boolean) => void | Promise<void>;
  configurationReceipt: (session: NativeSession) => void;
  setMode: (
    mode: string,
    requestedAgent?: string,
    renderedRow?: AgentInfo,
  ) => Promise<void>;
  draftAgentRow: (name: string, renderedRow?: AgentInfo) => AgentInfo | undefined;
  selectDraftAgent: (row: AgentInfo, mode: string) => void;
  applyDraftAgentDefaults: () => void;
  refreshDraftDefaults: () => Promise<void>;
  refreshModelCatalog: () => Promise<void>;
  hostScope: () => string | null;
  hostReadyFor: (projectId: string) => boolean;
  loadHostCatalog: (projectId: string) => Promise<void>;
  resumeProject: (
    projectId: string,
    trigger: HostLifecycleTrigger,
  ) => Promise<void>;
  getDraftFlavor: () => BrowserHostFlavor | undefined;
  getDraftConversationId: () => string | null;
  selectProjectDraft: (project: NativeProject) => void;
  clearBrowserDraftState: () => void;
  ensureDraftConversationId: () => string;
  connectBrowserConversation: (id: string, draft?: boolean) => Promise<void>;
  reconcileSubmission: (receipt: NativeOperation) => void;
  hasRetryRequest: (sessionId: string) => boolean;
  setRetryRequest: (
    sessionId: string,
    entry: { operationId: string; route: number; history: string },
  ) => void;
  deleteRetryRequest: (sessionId: string) => void;
  applyTheme: (preference: AppState["theme"]) => void;
  applyAccent: (preset: AppState["accent"]) => void;
  syncAccountPreferencesPatch: (patch: {
    theme?: AppState["theme"];
    locale?: AppState["locale"];
  }) => void;
  loadChildren: (append?: boolean) => Promise<void>;
  selectSessionTab: (mode: SessionViewMode, tab?: SessionPluginTab | null) => void;
}

async function historyTravel(
  ctx: SecondaryDispatchContext,
  id: string,
  params: Record<string, unknown>,
  current: () => boolean,
): Promise<NativeSnapshot["restored_input"]> {
  const operation = crypto.randomUUID();
  const previousLineage = ctx.getSubscription()?.snapshot.history_view?.lineage;
  const observe = () =>
    ctx.call<NativeOperation>("turn.get", { operation_id: operation }, id);
  let first: NativeSnapshot | NativeOperation;
  try {
    first = await ctx.call("history.travel", { ...params, operation_id: operation }, id);
  } catch (error) {
    if (!(error instanceof CommandError) || !error.outcomeUnknown || !current())
      throw error;
    first = await observe();
  }
  if (!current()) return;
  if ("messages" in first) {
    const previous = params.expected_checkpoint_id;
    const selected = (ctx.getState().history as { checkpoint_id?: string } | null)?.checkpoint_id;
    const restored = (first.history as { checkpoint_id?: string } | null)?.checkpoint_id;
    if (previous && selected !== previous && selected !== restored)
      throw Error(t("conversation.undoUnavailable"));
    ctx.snapshot(first);
    if (restored &&
      (ctx.getState().history as { checkpoint_id?: string } | null)?.checkpoint_id !== restored)
      throw Error(t("conversation.undoUnavailable"));
    return first.restored_input;
  }
  let receipt = first;
  for (let check = 0; check < 8 && current() &&
    (receipt.status === "accepted" || receipt.status === "recovery_pending"); check++) {
    await new Promise((resolve) => setTimeout(resolve, 150));
    if (current()) receipt = await observe();
  }
  if (!current()) return;
  if (receipt.id !== operation || receipt.session_id !== id)
    throw Error(t("error.history.unavailable"));
  const result = receipt.result as {
    error?: { message?: string; code?: string };
    travel?: { target?: { checkpoint_id?: string } };
    lineage?: string;
    restored_input?: NativeSnapshot["restored_input"];
  } | null;
  if (receipt.status === "recovery_pending" || receipt.status === "accepted")
    throw Error(t("conversation.historyRecoveryPending"));
  if (receipt.status !== "applied") {
    if (
      receipt.status === "failed" ||
      result?.error?.code === "travel_failed_unverified"
    ) {
      await ctx.reloadHistory(id).catch(() => {});
    }
    throw new CommandError(
      result?.error?.code ?? "history_rejected",
      result?.error?.message ?? t("error.history.unavailable"),
    );
  }

  const checkpoint = result?.travel?.target?.checkpoint_id;
  const matches = (reloaded = false) => {
    const view = ctx.getSubscription()?.snapshot;
    const currentCheckpoint = (view?.history as { checkpoint_id?: string } | null)
      ?.checkpoint_id;
    return !!checkpoint && currentCheckpoint === checkpoint &&
      view?.history_view?.lineage !== previousLineage &&
      (reloaded || view?.history_view?.lineage === result?.lineage ||
        (view?.history_transition?.operation_id === operation &&
          view.history_transition.lineage === view.history_view?.lineage));
  };
  for (let check = 0; current() && check < 6 && !matches(); check++) {
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  if (!current()) return;
  if (!matches()) {
    await ctx.reloadHistory(id);
    if (!current()) return;
    if (!matches(true)) throw Error(t("error.history.unavailable"));
  }
  return result?.restored_input;
}

export async function handleSecondaryDispatch(
  ctx: SecondaryDispatchContext,
  action: AppAction,
): Promise<{ handled: boolean; result?: unknown; mutateTranscript?: boolean }> {
  const state = ctx.getState();
  switch (action.type) {
    case "SettingsRequest": {
      const allowed = [
        "settings.get",
        "settings.set",
        "project.settings.get",
        "project.settings.set",
        "session.settings.get",
        "session.settings.set",
        "project.references.get",
        "project.references.set",
        "session.references.refresh",
        "provider.list",
        "provider.get",
        "provider.set",
        "provider.delete",
        "provider.discover",
      ];
      if (!allowed.includes(action.method))
        throw Error("Unsupported settings operation");
      const owner = state.authSession?.principal?.owner;
      const cycle = ctx.getLifecycle();
      const api = ctx.getApi();
      const result = await api.request(
        action.method,
        action.params ?? {},
        action.sessionId,
      );
      if (
        owner !== ctx.getState().authSession?.principal?.owner ||
        cycle !== ctx.getLifecycle() ||
        api !== ctx.getApi()
      )
        throw Error("Settings owner changed during request");
      if (["settings.set", "project.settings.set"].includes(action.method)) {
        const saved = result as SettingsSnapshot;
        if (action.method === "settings.set") {
          ctx.update({
            userSessionDefaults: saved.effective ?? null,
            projectSessionDefaults: null,
          });
        } else if (
          action.method === "project.settings.set" &&
          typeof action.params?.project_id === "string"
        ) {
          const targetProjectId = action.params.project_id;
          const latestState = ctx.getState();
          if (targetProjectId === latestState.draftWorkspace.projectId) {
            ctx.update({
              projectSessionDefaults: saved.effective
                ? {
                    projectId: targetProjectId,
                    effective: saved.effective,
                  }
                : null,
            });
          }
          if (
            ctx.hostReadyFor(targetProjectId) &&
            ctx.getState().hostConnection?.catalogError
          ) {
            void ctx.loadHostCatalog(targetProjectId);
          }
        }
        ctx.applyDraftAgentDefaults();
        await ctx.refreshDraftDefaults();
      }
      if (
        ["provider.set", "provider.delete", "provider.discover"].includes(
          action.method,
        )
      ) {
        try {
          await ctx.refreshModelCatalog();
          if (cycle === ctx.getLifecycle() && api === ctx.getApi())
            await ctx.refreshDraftDefaults();
        } catch (failure) {
          if (owner === ctx.getState().authSession?.principal?.owner)
            ctx.toast(
              t("ownerSettings.catalogRefreshFailed", {
                reason:
                  failure instanceof Error ? failure.message : String(failure),
              }),
            );
        }
      }
      return { handled: true, result };
    }
    case "SelectKnownProject":
    case "CreateSessionInProject": {
      const project = state.projects.find((p) => p.id === action.value);
      if (!project) throw Error(t("error.project.unknownAssigned"));
      ctx.selectProjectDraft(project);
      if (action.type === "CreateSessionInProject") ctx.newChat();
      const cycle = ctx.getLifecycle();
      await ctx.refreshDraftDefaults();
      if (
        cycle !== ctx.getLifecycle() ||
        ctx.getState().draftWorkspace.projectId !== project.id
      )
        return { handled: true };
      await ctx.resumeProject(
        project.id,
        action.type === "CreateSessionInProject"
          ? "resume_project:create_session"
          : "resume_project:select_project",
      );
      return { handled: true };
    }
    case "RefreshModelMetadata":
    case "LoadModelMetadata": {
      if (state.modelMetadataPending) return { handled: true };
      const cycle = ctx.getLifecycle();
      const catalogTicket = ctx.bumpCatalogRead();
      ctx.update({ modelMetadataPending: true, modelMetadataError: null });
      try {
        const result = await ctx.call<NativeModelCatalog>(
          action.type === "RefreshModelMetadata"
            ? "model.metadata.refresh"
            : "model.list",
          {},
          undefined,
        );
        if (cycle !== ctx.getLifecycle() || catalogTicket !== ctx.getCatalogRead())
          return { handled: true };
        ctx.update({
          availableModels: modelChoices(result),
          modelMetadataStatus: result.metadata_status ?? null,
        });
        await ctx.refreshDraftDefaults();
      } catch (error) {
        if (cycle === ctx.getLifecycle())
          reportDiagnostic("store", action.type, error);
        if (cycle === ctx.getLifecycle())
          ctx.update({
            modelMetadataError: `${t("models.metadata.failed")} ${diagnosticMessage(error)}`,
          });
      } finally {
        if (cycle === ctx.getLifecycle())
          ctx.update({ modelMetadataPending: false });
      }
      return { handled: true };
    }
    case "SelectDraftModel":
    case "SelectModelVariant": {
      if (state.modelSelectionPending) throw Error(t("error.model.updating"));
      if (state.isCreatingSession || state.modeSelectionPending)
        throw Error(t("error.model.busy"));
      const session = state.sessions.find(
        (item) => item.id === state.sessionId,
      );
      if (
        !ctx.editableComposer() ||
        session?.archived ||
        (!!state.sessionId && !ctx.supports("session.set_model"))
      )
        throw Error(t("composer.mode.unavailable"));
      if (session?.parentID) throw Error(t("error.model.childSession"));
      const current = selectedModel(state);
      const requested =
        action.type === "SelectDraftModel" ? action.value : current;
      const model = state.availableModels.find(
        (item) =>
          item.id === requested?.id &&
          item.providerId === requested?.providerId,
      );
      if (!model) throw Error(t("error.model.notConfigured"));
      const variant = action.type === "SelectModelVariant" ? action.value : null;
      if (variant !== null && !model.variants.includes(variant))
        throw Error(t("error.model.effortUnsupported"));
      if (!state.sessionId) {
        ctx.update({
          draftModel: { ...model, variant },
          popup: { type: "none" },
        });
        return { handled: true };
      }
      const id = state.sessionId;
      const cycle = ctx.getLifecycle();
      const route = ctx.getAttaching();
      ctx.update({ modelSelectionPending: true });
      try {
        const snapshot = await ctx.call<NativeSnapshot>(
          "session.set_model",
          {
            expected_revision: session?.revision,
            provider_id: model.providerId,
            model: model.id,
            variant,
          },
          id,
        );
        if (
          cycle !== ctx.getLifecycle() ||
          route !== ctx.getAttaching() ||
          ctx.getState().sessionId !== id
        )
          return { handled: true };
        ctx.configurationReceipt(snapshot.session);
        ctx.update({ popup: { type: "none" } });
      } finally {
        if (
          cycle === ctx.getLifecycle() &&
          route === ctx.getAttaching() &&
          ctx.getState().sessionId === id
        )
          ctx.update({ modelSelectionPending: false });
      }
      return { handled: true };
    }
    case "SetAgentMode":
      return {
        handled: true,
        result: await ctx.setMode(action.mode, action.agent, action.catalogRow),
      };
    case "SetMode":
      return { handled: true, result: await ctx.setMode(action.value) };
    case "SetAgent": {
      if (
        state.sessionAttachingId ||
        state.isCreatingSession ||
        state.modeSelectionPending ||
        state.compactInflight ||
        !hostReadiness(state).ready
      )
        throw Error(t("composer.mode.unavailable"));
      if (state.sessionId)
        throw Error(t("error.agent.fixedInSession"));
      const agent = ctx.draftAgentRow(action.value, action.catalogRow);
      const modes =
        agent?.modes.filter((mode) => mode.role !== "sub_agent") ?? [];
      if (!agent || !modes.length)
        throw Error(t("error.agent.noMainMode"));
      ctx.selectDraftAgent(
        agent,
        modes.some((mode) => mode.name === state.draftMode)
          ? state.draftMode
          : modes[0].name,
      );
      return { handled: true };
    }
    case "OpenSessionPermissionsDialog": {
      if (!state.sessionId) return { handled: true };
      ctx.update({
        popup: {
          type: "sessionPermissions",
          sessionId: state.sessionId,
          requestId: crypto.randomUUID(),
        },
      });
      return { handled: true };
    }
    case "LoadSessionPermissions":
    case "SaveSessionPermissions": {
      const sessionId = String(action.sessionId ?? "");
      const requestId = action.requestId;
      const cycle = ctx.getLifecycle();
      const route = ctx.getAttaching();
      const selected = state.sessions.find((item) => item.id === sessionId);
      const saving = action.type === "SaveSessionPermissions";
      if (
        !sessionId ||
        sessionId !== state.sessionId ||
        state.popup.type !== "sessionPermissions" ||
        state.popup.sessionId !== sessionId ||
        state.popup.requestId !== requestId
      )
        throw Error(t("sessionPermissions.stale"));
      if (saving && (!selected || selected.parentID || selected.archived))
        throw Error(t("sessionPermissions.readOnly"));
      const policy = await ctx.call<PolicySnapshot>(
        saving ? "permission.set" : "permission.get",
        saving
          ? {
              expected_revision: action.expectedRevision,
              overrides: action.config.overrides,
              review: action.config.review,
            }
          : {},
        sessionId,
      );
      const latest = ctx.getState();
      if (
        cycle !== ctx.getLifecycle() ||
        route !== ctx.getAttaching() ||
        sessionId !== latest.sessionId ||
        latest.popup.type !== "sessionPermissions" ||
        latest.popup.requestId !== requestId
      )
        throw Error(t("sessionPermissions.stale"));
      if (latest.policy == null || policy.revision >= latest.policy.revision)
        ctx.update({ policy });
      return { handled: true, result: policy };
    }
    case "SetPermissions": {
      const sessionId = state.sessionId;
      const cycle = ctx.getLifecycle();
      const route = ctx.getAttaching();
      if (!sessionId) throw Error("Session is required");
      const policy = await ctx.call<PolicySnapshot>(
        "permission.set",
        {
          expected_revision: action.expectedRevision,
          overrides: action.overrides,
          review: action.review,
        },
        sessionId,
      );
      const latest = ctx.getState();
      if (
        cycle === ctx.getLifecycle() &&
        route === ctx.getAttaching() &&
        sessionId === latest.sessionId &&
        (latest.policy == null || policy.revision >= latest.policy.revision)
      ) {
        ctx.update({ policy });
      }
      return { handled: true, result: policy };
    }
    case "ForkSession": {
      const id = String(action.value ?? "");
      const targetMessageId = action.targetMessageId;
      const expectedCheckpointId = action.expectedCheckpointId;
      const isTurnFork = !!targetMessageId;
      const targetKey = targetMessageId ? `${id}:${targetMessageId}` : id;
      const source = state.sessions.find((item) => item.id === id);
      if (state.forkPending) return { handled: true };
      if (state.forkUnknown?.[id])
        throw Error(t("error.fork.unknownRefresh"));
      const baseBlocked =
        !source ||
        source.parentID ||
        source.archived ||
        id !== state.sessionId ||
        !state.authSession?.authenticated ||
        state.isCreatingSession ||
        state.historyMutationPending;
      const latestOnlyBlocked =
        ctx.getSubscription()?.snapshot.session.id !== id ||
        state.connection !== "ws" ||
        state.agentInitRetryRequired ||
        state.transcript.sessionStatus !== "idle" ||
        state.compactInflight ||
        state.modeSelectionPending ||
        state.modelSelectionPending;
      if (baseBlocked || (!isTurnFork && latestOnlyBlocked))
        throw Error(t("error.fork.requireReadySource"));
      const cycle = ctx.getLifecycle();
      const knownTarget = state.forkTargets?.[targetKey];
      if (knownTarget) {
        ctx.update({ forkPending: id, menuSession: null });
        try {
          await ctx.attach(knownTarget);
          if (cycle !== ctx.getLifecycle()) return { handled: true };
          const targets = { ...ctx.getState().forkTargets };
          delete targets[targetKey];
          ctx.update({ forkTargets: targets });
        } finally {
          if (cycle === ctx.getLifecycle()) ctx.update({ forkPending: null });
        }
        return { handled: true };
      }
      const route = ctx.getAttaching();
      const operationId = crypto.randomUUID();
      ctx.update({ forkPending: id, menuSession: null });
      let allocated = false;
      let forkAttempted = false;
      if (source.hostFlavor === "android_sandbox")
        throw Error(t("mobileHost.remoteNotice"));
      const conversationId =
        source.hostFlavor === "browser_sandbox"
          ? crypto.randomUUID()
          : undefined;
      let target: NativeSession;
      try {
        if (conversationId) {
          const owner = state.authSession?.principal?.owner;
          if (!owner) throw Error(t("browserHost.authenticationRequired"));
          // Attach only the fresh destination route. The source presentation
          // and running Host remain authoritative until fork commits.
          await ctx
            .getApi()
            .connectBrowserConversation(
              conversationId,
              owner,
              "browser_sandbox",
            );
        }
        forkAttempted = true;
        target = await ctx.call<NativeSession>(
          "session.fork",
          {
            operation_id: operationId,
            ...(isTurnFork ? {} : { expected_revision: source.revision }),
            ...(targetMessageId ? { target_message_id: targetMessageId } : {}),
            ...(expectedCheckpointId
              ? { expected_checkpoint_id: expectedCheckpointId }
              : {}),
            ...(conversationId ? { conversation_id: conversationId } : {}),
          },
          id,
        );
        allocated = true;
      } catch (error) {
        if (conversationId && !forkAttempted)
          await ctx.getApi().disconnectBrowserConversation(conversationId);
        // Once fork was sent, even a terminal failure can follow destination
        // allocation. Retain that exact Host until allocation is reconciled.
        // Unknown outcomes additionally block another fork allocation.
        if (
          cycle === ctx.getLifecycle() &&
          error instanceof CommandError &&
          error.outcomeUnknown
        ) {
          ctx.update({
            forkUnknown: {
              ...ctx.getState().forkUnknown,
              [id]: operationId,
            },
          });
          throw Error(t("error.fork.unknownNoRetry"));
        }
        throw error;
      } finally {
        if (!allocated && cycle === ctx.getLifecycle())
          ctx.update({ forkPending: null });
      }
      if (cycle !== ctx.getLifecycle()) return { handled: true };
      ctx.upsert(target);
      ctx.update({
        sessions: [...ctx.getState().sessions],
        forkTargets: { ...ctx.getState().forkTargets, [targetKey]: target.id },
      });
      try {
        if (route !== ctx.getAttaching() || ctx.getState().sessionId !== id)
          return { handled: true };
        // Allocation is complete. A failed attach can be retried from the new
        // list row; it must never cause a second fork allocation.
        await ctx.attach(target.id);
        if (cycle !== ctx.getLifecycle()) return { handled: true };
        const targets = { ...ctx.getState().forkTargets };
        delete targets[targetKey];
        ctx.update({ forkTargets: targets });
      } finally {
        if (cycle === ctx.getLifecycle()) ctx.update({ forkPending: null });
      }
      return { handled: true };
    }
    case "RevertTurn": {
      if (state.agentInitRetryRequired)
        throw Error(t("sessionRecovery.initNotice"));
      const id = state.sessionId;
      const messageId = String(action.value ?? "");
      const target = state.transcript.blocks.find(
        (block) =>
          block.messageId === messageId &&
          block.role === "user" &&
          isDirectUserSource(block.payload.source) &&
          !block.temporary,
      );
      const checkpointId = (
        state.history as { checkpoint_id?: string } | null
      )?.checkpoint_id;
      if (
        !id ||
        !target ||
        !checkpointId ||
        !ctx.editableComposer() ||
        state.transcript.sessionStatus === "busy" ||
        state.transcript.inboxActive ||
        state.compactInflight ||
        state.isCreatingSession ||
        state.imageIntakePending ||
        state.historyMutationPending ||
        state.inboxPending ||
        state.retryPending
      )
        throw Error(t("conversation.undoUnavailable"));
      const cycle = ctx.getLifecycle(),
        route = ctx.getComposerRoute(),
        epoch = ctx.getDraftEpoch();
      const draft = state.composer,
        images = state.composerImages;
      ctx.update({ historyMutationPending: true });
      try {
        const current = () =>
          cycle === ctx.getLifecycle() &&
          route === ctx.getComposerRoute() &&
          id === ctx.getState().sessionId;
        const restoredInput = await historyTravel(
          ctx,
          id,
          { direction: "undo", message_id: messageId, expected_checkpoint_id: checkpointId },
          current,
        );
        if (!current()) return { handled: true };
        if (restoredInput?.message_id !== messageId)
          throw Error(t("conversation.undoRestoreMissing"));
        const afterSnapshot = ctx.getState();
        if (
          epoch !== ctx.getDraftEpoch() ||
          afterSnapshot.imageIntakePending ||
          afterSnapshot.composer !== draft ||
          afterSnapshot.composerImages !== images
        ) {
          ctx.toast(t("conversation.undoDraftChanged"));
          return { handled: true };
        }
        const parts = restoredInput.parts;
        const restored = await historicalImages(
          parts,
          id,
          messageId,
          ctx.getApi(),
          afterSnapshot.capabilities?.limits ?? {},
          () => {
            const cur = ctx.getState();
            return (
              cycle === ctx.getLifecycle() &&
              route === ctx.getComposerRoute() &&
              id === cur.sessionId &&
              epoch === ctx.getDraftEpoch() &&
              cur.composer === draft &&
              cur.composerImages === images
            );
          },
        );
        if (!restored) return { handled: true };
        const afterRestore = ctx.getState();
        if (
          cycle !== ctx.getLifecycle() ||
          route !== ctx.getComposerRoute() ||
          id !== afterRestore.sessionId ||
          epoch !== ctx.getDraftEpoch() ||
          afterRestore.composer !== draft ||
          afterRestore.composerImages !== images
        ) {
          for (const image of restored)
            URL.revokeObjectURL(image.previewUrl);
          return { handled: true };
        }
        ctx.clearComposer();
        ctx.update({
          composer: parts
            .filter((part) => part.type === "text")
            .map((part) => part.text ?? "")
            .join("\n"),
          composerImages: restored,
        });
      } finally {
        if (
          cycle === ctx.getLifecycle() &&
          route === ctx.getComposerRoute() &&
          id === ctx.getState().sessionId
        )
          ctx.update({ historyMutationPending: false });
      }
      return { handled: true };
    }
    case "RetryTurn": {
      if (state.agentInitRetryRequired)
        throw Error(t("sessionRecovery.initNotice"));
      const id = state.sessionId;
      const failedOperationId = String(action.value ?? "");
      if (
        !id ||
        !failedOperationId ||
        failedOperationId !== state.retryOperationId ||
        !ctx.editableComposer() ||
        !state.capabilities?.methods.includes("turn.retry") ||
        state.transcript.sessionStatus === "busy" ||
        state.isCreatingSession ||
        state.historyMutationPending ||
        state.inboxPending ||
        ctx.hasRetryRequest(id)
      )
        throw Error(t("conversation.retryUnavailable"));
      const cycle = ctx.getLifecycle(),
        route = ctx.getComposerRoute();
      const operationId = crypto.randomUUID();
      ctx.setRetryRequest(id, {
        operationId,
        route,
        history: JSON.stringify(state.history),
      });
      ctx.update({ retryPending: true });
      try {
        const receipt = await ctx.call<NativeOperation>(
          "turn.retry",
          {
            operation_id: operationId,
            failed_operation_id: failedOperationId,
          },
          id,
        );
        if (cycle !== ctx.getLifecycle()) return { handled: true };
        ctx.reconcileSubmission(receipt);
        if (
          route === ctx.getComposerRoute() &&
          id === ctx.getState().sessionId
        )
          ctx.update({ retryOperationId: null });
      } catch (error) {
        if (cycle !== ctx.getLifecycle()) return { handled: true };
        if (error instanceof CommandError && error.outcomeUnknown) {
          if (
            route === ctx.getComposerRoute() &&
            id === ctx.getState().sessionId
          )
            ctx.toast(t("conversation.retryUnknown"), "error");
          try {
            const receipt = await ctx.call<NativeOperation>(
              "turn.get",
              { operation_id: operationId },
              id,
            );
            if (cycle === ctx.getLifecycle()) ctx.reconcileSubmission(receipt);
          } catch {
            /* Observation failure never authorizes mutation replay. */
          }
          return { handled: true };
        }
        ctx.deleteRetryRequest(id);
        if (
          route === ctx.getComposerRoute() &&
          id === ctx.getState().sessionId
        )
          ctx.update({ retryPending: false });
        throw error;
      }
      return { handled: true };
    }
    case "HistoryUndo":
    case "HistoryRedo": {
      if (state.agentInitRetryRequired)
        throw Error(t("sessionRecovery.initNotice"));
      if (
        state.historyMutationPending ||
        state.inboxPending ||
        state.retryPending ||
        state.isCreatingSession ||
        state.historyAvailable?.[
          action.type === "HistoryRedo" ? "redo" : "undo"
        ] === false
      )
        throw Error(t("error.history.unavailable"));
      const id = state.sessionId,
        cycle = ctx.getLifecycle(),
        route = ctx.getComposerRoute();
      ctx.update({ historyMutationPending: true });
      try {
        const expected = (state.history as { checkpoint_id?: string } | null)
          ?.checkpoint_id;
        if (!id) throw Error(t("error.history.unavailable"));
        await historyTravel(ctx, id, {
          direction: action.type === "HistoryRedo" ? "redo" : "undo",
          ...(expected ? { expected_checkpoint_id: expected } : {}),
        }, () =>
          cycle === ctx.getLifecycle() &&
          route === ctx.getComposerRoute() &&
          id === ctx.getState().sessionId,
        );
      } finally {
        if (
          cycle === ctx.getLifecycle() &&
          route === ctx.getComposerRoute() &&
          id === ctx.getState().sessionId
        )
          ctx.update({ historyMutationPending: false });
      }
      return { handled: true };
    }
    case "Checkpoint":
      if (state.agentInitRetryRequired)
        throw Error(t("sessionRecovery.initNotice"));
      await ctx.call("checkpoint.create");
      return { handled: true };
    case "ToggleTheme":
    case "SetTheme": {
      const theme =
        action.type === "ToggleTheme"
          ? state.resolvedTheme === "dark"
            ? "light"
            : "dark"
          : normalizeThemePreference(action.value);
      savePreference("theme", theme);
      ctx.applyTheme(theme);
      ctx.syncAccountPreferencesPatch({ theme });
      return { handled: true };
    }
    case "SetAccent": {
      const accent = normalizeAccentPreset(action.value);
      savePreference("accent", accent);
      ctx.applyAccent(accent);
      return { handled: true };
    }
    case "ToggleRail":
      ctx.update({ railCollapsed: !state.railCollapsed });
      savePreference("railCollapsed", ctx.getState().railCollapsed);
      return { handled: true };
    case "FitPluginRail":
      if (
        !state.rightRailCollapsed &&
        !state.railCollapsed &&
        window.innerWidth >= 1000 &&
        window.innerWidth < 1200
      )
        ctx.update({ railCollapsed: true });
      return { handled: true };
    case "ToggleRightRail": {
      const opening = state.rightRailCollapsed;
      ctx.update({
        rightRailCollapsed: !opening,
        ...(opening && window.innerWidth >= 1000 && window.innerWidth < 1200
          ? { railCollapsed: true }
          : {}),
      });
      savePreference("rightRailCollapsed", ctx.getState().rightRailCollapsed);
      return { handled: true };
    }
    case "SetRightOverlay":
      ctx.update({ rightOverlayOpen: Boolean(action.value) });
      return { handled: true };
    case "SetRightRailWidth":
      ctx.update({ rightRailWidth: Number(action.value) });
      savePreference("rightRailWidth", action.value);
      return { handled: true };
    case "SetConversationWidth":
      ctx.update({ conversationWidth: Number(action.value) });
      savePreference("conversationWidth", action.value);
      return { handled: true };
    case "ShowToast":
      ctx.toast(String(action.text ?? action.value ?? ""), action.kind);
      return { handled: true };
    case "DismissToast":
      ctx.update({ toast: null });
      return { handled: true };
    case "OpenCreateProjectDialog":
      ctx.update({
        popup: { type: "createProject" },
        showWorkspaceDropdown: false,
      });
      return { handled: true };
    case "OpenRemoteConnectDialog": {
      const projectId = action.projectId ?? action.value;
      if (!projectId || !state.projects.some((p) => p.id === projectId))
        return { handled: true };
      ctx.update({
        popup: {
          type: "remoteConnect",
          projectId,
          error: action.error,
          endpoint: action.endpoint,
          transport: action.transport,
        },
        showWorkspaceDropdown: false,
      });
      return { handled: true };
    }
    case "SelectDraftWorkspace": {
      const flavor: BrowserHostFlavor = "browser_sandbox";
      // A mode choice always starts a new immutable conversation identity.
      const existing = !!state.sessionId;
      if (existing) ctx.newChat(false);
      const oldId = existing ? null : ctx.getDraftConversationId();
      const changed = ctx.getDraftFlavor() !== flavor;
      if (existing || changed || !oldId) {
        ctx.clearBrowserDraftState();
      }
      try {
        localStorage.setItem(
          "microcrab.host-project.v2:" +
            hostPreferenceScope(ctx.getApi().base, state.authSession),
          "",
        );
      } catch {
        // Workspace selection does not require persistent preferences.
      }
      try {
        localStorage.setItem(
          "microcrab.conversation-flavor.v1:" + ctx.hostScope(),
          flavor,
        );
      } catch {}
      const draftId = ctx.ensureDraftConversationId();
      ctx.update({
        draftWorkspace: { kind: flavor },
        showWorkspaceDropdown: false,
      });
      const defaultsCycle = ctx.getLifecycle();
      await ctx.refreshDraftDefaults();
      if (defaultsCycle !== ctx.getLifecycle() || ctx.getDraftFlavor() !== flavor)
        return { handled: true };
      if (changed && oldId)
        await ctx.getApi().disconnectBrowserConversation(oldId);
      await ctx.connectBrowserConversation(draftId, true);
      return { handled: true };
    }
    case "OpenSettings":
      ctx.update({ popup: { type: "settings", tab: "backend" } });
      return { handled: true };
    case "SetSettingsTab":
      if (state.popup.type === "settings")
        ctx.update({ popup: { ...state.popup, tab: action.value } });
      return { handled: true };
    case "OpenProjectSettings": {
      const projectId = String(action.value ?? action.projectId ?? "");
      const tab = action.tab ?? "host";
      ctx.update({
        popup: { type: "projectSettings", projectId, tab },
        menuProject: null,
      });
      return { handled: true };
    }
    case "SetProjectSettingsTab":
      if (state.popup.type !== "projectSettings") return { handled: true };
      ctx.update({ popup: { ...state.popup, tab: action.value } });
      return { handled: true };
    case "OpenTeamworkSettings": {
      const teamworkId = action.teamworkId ?? null;
      const tab = action.tab ?? "general";
      ctx.update({
        popup: { type: "teamworkSettings", teamworkId, tab },
      });
      return { handled: true };
    }
    case "SetTeamworkSettingsTab":
      if (state.popup.type !== "teamworkSettings") return { handled: true };
      ctx.update({ popup: { ...state.popup, tab: action.value } });
      return { handled: true };
    case "RefreshTeamworks": {
      const listed = await ctx.getApi().listTeamworks();
      ctx.update({ teamworks: listed.items });
      return { handled: true, result: listed.items };
    }
    case "CreateTeamwork": {
      const payload = action.payload.operation_id
        ? action.payload
        : { ...action.payload, operation_id: crypto.randomUUID() };
      const created = await ctx.getApi().createTeamwork(payload);
      const listed = await ctx.getApi().listTeamworks().catch(() => ({ items: [...state.teamworks, created] }));
      ctx.update({
        teamworks: listed.items,
        popup: { type: "teamworkSettings", teamworkId: created.id, tab: "members" },
      });
      if (action.attachAfter) {
        await ctx.attach(created.teamwork_session_id);
      }
      return { handled: true, result: created };
    }
    case "UpdateTeamwork": {
      const payload = action.payload.operation_id
        ? action.payload
        : { ...action.payload, operation_id: crypto.randomUUID() };
      const updated = await ctx.getApi().updateTeamwork(action.teamworkId, payload);
      const listed = await ctx.getApi().listTeamworks().catch(() => ({
        items: state.teamworks.map((tw) => (tw.id === updated.id ? updated : tw)),
      }));
      ctx.update({ teamworks: listed.items });
      return { handled: true, result: updated };
    }
    case "ReplaceTeamworkMembers": {
      const payload = action.payload.operation_id
        ? action.payload
        : { ...action.payload, operation_id: crypto.randomUUID() };
      const updated = await ctx.getApi().replaceTeamworkMembers(action.teamworkId, payload);
      const listed = await ctx.getApi().listTeamworks().catch(() => ({
        items: state.teamworks.map((tw) => (tw.id === updated.id ? updated : tw)),
      }));
      ctx.update({ teamworks: listed.items });
      return { handled: true, result: updated };
    }
    case "DeleteTeamwork": {
      const res = await ctx.getApi().deleteTeamwork(
        action.teamworkId,
        action.deleteSession ?? false,
        undefined,
        crypto.randomUUID(),
      );
      const listed = await ctx.getApi().listTeamworks().catch(() => ({
        items: state.teamworks.filter((tw) => tw.id !== action.teamworkId),
      }));
      ctx.update({
        teamworks: listed.items,
        popup: { type: "none" },
      });
      return { handled: true, result: res };
    }
    case "CloseTeamworkDialogue": {
      const res = await ctx.getApi().closeTeamworkDialogue(action.teamworkId, action.dialogueId, action.alias);
      const listed = await ctx.getApi().listTeamworks().catch(() => ({ items: state.teamworks }));
      ctx.update({ teamworks: listed.items });
      return { handled: true, result: res };
    }
    case "SetLocale": {
      const locale = normalizeLocalePreference(action.value);
      savePreference("locale", locale);
      const resolvedLocale = syncLocaleFromPreference(locale);
      ctx.update({ locale, resolvedLocale });
      ctx.syncAccountPreferencesPatch({ locale });
      return { handled: true };
    }
    case "OpenSearch":
      ctx.update({ popup: { type: "search", query: "" } });
      return { handled: true };
    case "SetSearchQuery":
      if (state.popup.type === "search")
        ctx.update({ popup: { ...state.popup, query: action.value } });
      return { handled: true };
    case "SelectSearchSession":
      ctx.update({ popup: { type: "none" } });
      await ctx.attach(action.value);
      return { handled: true };
    case "OpenModelSelect":
      ctx.update({ popup: { type: "modelSelect", query: "" } });
      return { handled: true };
    case "SetModelSearchQuery":
      if (state.popup.type === "modelSelect")
        ctx.update({ popup: { ...state.popup, query: action.value } });
      return { handled: true };
    case "ToggleWorkspaceDropdown":
      ctx.update({ showWorkspaceDropdown: !state.showWorkspaceDropdown });
      return { handled: true };
    case "CloseDropdowns":
      ctx.update({
        showWorkspaceDropdown: false,
        showRunningToolsMenu: false,
        showSubagentsMenu: false,
      });
      return { handled: true };
    case "CopyText":
      await navigator.clipboard.writeText(action.value);
      return { handled: true };
    case "SelectPluginTab": {
      const pluginId = action.value;
      const plugin = ctx
        .getPlugins()
        .registry?.getSnapshot()
        .find(
          (entry) =>
            entry.manifest.id === pluginId &&
            entry.manifest.targets.includes("session-tab"),
        );
      if (
        state.sessionId &&
        plugin &&
        !(
          state.popup.type === "subagentDetail" &&
          state.popup.parentId === state.sessionId
        ) &&
        ctx.getPlugins().registry?.isEnabled(pluginId, state.sessionId)
      )
        ctx.selectSessionTab("chat", { sessionId: state.sessionId, pluginId });
      return { handled: true };
    }
    case "SelectViewTab":
      if (
        action.value === "chat" ||
        action.value === "trajectory" ||
        ((action.value === "state" || action.value === "prompt" || action.value === "plugin-management") &&
          state.sessionId &&
          state.popup.type !== "subagentDetail")
      )
        ctx.selectSessionTab(action.value);
      return { handled: true };
    case "ToggleRunningToolsMenu":
      ctx.update({ showRunningToolsMenu: !state.showRunningToolsMenu });
      return { handled: true };
    case "ToggleSubagentsMenu":
      ctx.update({ showSubagentsMenu: !state.showSubagentsMenu });
      if (!state.showSubagentsMenu) void ctx.loadChildren();
      return { handled: true };
    case "ToggleBlockFold": {
      const block = state.transcript.blocks.find((b) => b.id === action.value);
      if (block)
        block.fold = block.fold === "collapsed" ? "expanded" : "collapsed";
      return { handled: true, mutateTranscript: true };
    }
    case "ToggleTurnFold":
    case "ToggleRoundFold": {
      const field =
        action.type === "ToggleTurnFold" ? "turnFolds" : "roundFolds";
      state.transcript[field][action.value] =
        state.transcript[field][action.value] === "collapsed"
          ? "expanded"
          : "collapsed";
      return { handled: true, mutateTranscript: true };
    }
    case "SetRoundAccordion":
      state.transcript.roundAccordion[action.turnId] = action.value;
      return { handled: true, mutateTranscript: true };
    default:
      return { handled: false };
  }
}
