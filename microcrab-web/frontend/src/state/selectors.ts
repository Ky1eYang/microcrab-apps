import { userTaskInputAllowed } from "../client/session-kind";
import type {
  AppState,
  Block,
  NativeStatistics,
  Transcript,
} from "../client/types";
import { hostReadiness } from "./host-readiness";
import { activeSession, selectedModel } from "./model";

export interface SessionRowTranscriptSlice {
  connected: boolean;
  sessionStatus: Transcript["sessionStatus"];
  awaitingInteraction: boolean;
}

const INERT_ROW_TRANSCRIPT: SessionRowTranscriptSlice = Object.freeze({
  connected: false,
  sessionStatus: "idle",
  awaitingInteraction: false,
});

export function transcriptAwaitingInteraction(transcript: Transcript): boolean {
  return (
    (transcript.pendingPermission?.requests?.length ?? 0) > 0 ||
    transcript.pendingQuestions.length > 0
  );
}

/** Subscribes only to the active session's coarse row status; ignores streaming text deltas. */
export function selectSessionRowTranscript(
  state: AppState,
  sessionId: string,
): SessionRowTranscriptSlice {
  if (state.page !== "conversation" || state.sessionId !== sessionId) {
    return INERT_ROW_TRANSCRIPT;
  }
  return {
    connected: state.transcript.connected,
    sessionStatus: state.transcript.sessionStatus,
    awaitingInteraction: transcriptAwaitingInteraction(state.transcript),
  };
}

export function sameSessionRowTranscript(
  a: SessionRowTranscriptSlice,
  b: SessionRowTranscriptSlice,
): boolean {
  return (
    a.connected === b.connected &&
    a.sessionStatus === b.sessionStatus &&
    a.awaitingInteraction === b.awaitingInteraction
  );
}

export interface SessionRailTranscriptSlice {
  connected: boolean;
  awaitingInteraction: boolean;
}

export function selectSessionRailTranscript(
  state: AppState,
): SessionRailTranscriptSlice {
  return {
    connected: state.transcript.connected,
    awaitingInteraction: transcriptAwaitingInteraction(state.transcript),
  };
}

export function sameSessionRailTranscript(
  a: SessionRailTranscriptSlice,
  b: SessionRailTranscriptSlice,
): boolean {
  return (
    a.connected === b.connected &&
    a.awaitingInteraction === b.awaitingInteraction
  );
}

/** Builds a collision-free subagent key without allocating when no subagent blocks exist. */
export function selectHeaderSubagentKey(
  blocks: readonly Block[],
  isSubagent: (block: Block) => boolean,
  getChildId: (block: Block) => string,
): string {
  let rows: unknown[] | null = null;
  for (let i = 0; i < blocks.length; i++) {
    const block = blocks[i];
    if (!isSubagent(block)) continue;
    if (!rows) rows = [];
    rows.push([
      getChildId(block),
      block.tool?.childTarget,
      block.tool?.input?.subagent,
      block.tool?.input?.prompt,
      block.tool?.childBinding,
      block.tool?.status,
      block.temporary,
      block.payload.structured?.status,
    ]);
  }
  return rows ? JSON.stringify(rows) : "";
}

export interface StatisticsDockSlice {
  sessionId: string | null;
  statistics: NativeStatistics | null;
  providerId: string;
  modelId: string;
  variant: string;
  contextWindowTokens: number | null | undefined;
  resolvedLocale: AppState["resolvedLocale"];
}

export function selectStatisticsDockSlice(
  state: AppState,
  hasExplicitStatistics: boolean,
): StatisticsDockSlice {
  const selection = hasExplicitStatistics ? null : selectedModel(state);
  const catalog =
    selection &&
    state.availableModels.find(
      (model) =>
        model.id === selection.id && model.providerId === selection.providerId,
    );
  return {
    sessionId: state.sessionId,
    statistics: hasExplicitStatistics ? null : state.statistics,
    providerId: selection?.providerId ?? "",
    modelId: selection?.id ?? "",
    variant: selection?.variant ?? "",
    contextWindowTokens: catalog?.contextWindowTokens,
    resolvedLocale: state.resolvedLocale,
  };
}

export function sameStatisticsDockSlice(
  a: StatisticsDockSlice,
  b: StatisticsDockSlice,
): boolean {
  return (
    a.sessionId === b.sessionId &&
    Object.is(a.statistics, b.statistics) &&
    a.providerId === b.providerId &&
    a.modelId === b.modelId &&
    a.variant === b.variant &&
    a.contextWindowTokens === b.contextWindowTokens &&
    a.resolvedLocale === b.resolvedLocale
  );
}

export interface QueueDockSlice {
  sessionId: string | null;
  steer: Transcript["steer"];
  queue: Transcript["queue"];
  inboxPaused: boolean;
  inboxActive: boolean;
  inboxId: string | undefined;
  sessionStatus: Transcript["sessionStatus"];
  staged: NonNullable<AppState["inboxRetrieved"]>[string] | undefined;
  inboxMutations: AppState["inboxMutations"];
  retryOperationId: AppState["retryOperationId"];
  inboxPending: boolean;
  sessionAttachingId: AppState["sessionAttachingId"];
  activeSessionExists: boolean;
  activeSessionArchived: boolean;
  blocked: boolean;
  draftOccupied: boolean;
  canRemove: boolean;
  canUpdate: boolean;
  canResume: boolean;
  resolvedLocale: AppState["resolvedLocale"];
}

export function selectQueueDockSlice(state: AppState): QueueDockSlice {
  const active = activeSession(state);
  const methods = state.capabilities?.methods;
  const blocked =
    !userTaskInputAllowed(active, state.publicState) ||
    state.connection !== "ws" ||
    !!state.sessionTransportRecovery ||
    !state.authSession?.authenticated ||
    !hostReadiness(state).ready ||
    state.historyMutationPending ||
    state.retryPending ||
    state.compactInflight ||
    state.isCreatingSession;
  const draftOccupied =
    state.composer.length > 0 ||
    state.composerImages.length > 0 ||
    state.imageIntakePending;
  return {
    sessionId: state.sessionId,
    steer: state.transcript.steer,
    queue: state.transcript.queue,
    inboxPaused: state.transcript.inboxPaused === true,
    inboxActive: state.transcript.inboxActive === true,
    inboxId: state.transcript.inboxId,
    sessionStatus: state.transcript.sessionStatus,
    staged: state.sessionId ? state.inboxRetrieved?.[state.sessionId] : undefined,
    inboxMutations: state.inboxMutations,
    retryOperationId: state.retryOperationId,
    inboxPending: state.inboxPending === true,
    sessionAttachingId: state.sessionAttachingId,
    activeSessionExists: !!active,
    activeSessionArchived: !!active?.archived,
    blocked,
    draftOccupied,
    canRemove: methods?.includes("inbox.remove") === true,
    canUpdate: methods?.includes("inbox.update") === true,
    canResume: methods?.includes("inbox.resume") === true,
    resolvedLocale: state.resolvedLocale,
  };
}

export function sameQueueDockSlice(a: QueueDockSlice, b: QueueDockSlice): boolean {
  return (
    a.sessionId === b.sessionId &&
    Object.is(a.steer, b.steer) &&
    Object.is(a.queue, b.queue) &&
    a.inboxPaused === b.inboxPaused &&
    a.inboxActive === b.inboxActive &&
    a.inboxId === b.inboxId &&
    a.sessionStatus === b.sessionStatus &&
    Object.is(a.staged, b.staged) &&
    Object.is(a.inboxMutations, b.inboxMutations) &&
    a.retryOperationId === b.retryOperationId &&
    a.inboxPending === b.inboxPending &&
    a.sessionAttachingId === b.sessionAttachingId &&
    a.activeSessionExists === b.activeSessionExists &&
    a.activeSessionArchived === b.activeSessionArchived &&
    a.blocked === b.blocked &&
    a.draftOccupied === b.draftOccupied &&
    a.canRemove === b.canRemove &&
    a.canUpdate === b.canUpdate &&
    a.canResume === b.canResume &&
    a.resolvedLocale === b.resolvedLocale
  );
}
