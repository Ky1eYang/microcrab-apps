import type { AppState } from "../../client/types";
import type { ConversationItem } from "./groupBlocks";

export function chunks(items: ConversationItem[]) {
  const result: { assistant: boolean; items: ConversationItem[] }[] = [];
  for (const item of items) {
    const assistant =
      item.type === "tools" ||
      item.type === "subagents" ||
      (item.type === "single" && item.blocks[0].role === "assistant");
    if (assistant && result.at(-1)?.assistant)
      result[result.length - 1].items.push(item);
    else result.push({ assistant, items: [item] });
  }
  return result;
}
export function retainRenderKeys<T>(
  entries: { item: T; ids: string[]; fallback: () => string }[],
  cache: Map<string, string>,
  priority: (id: string) => number,
) {
  // Match all destinations before updating the cache. Otherwise an earlier split
  // can consume the parent that still owns the user's focused/selected detail.
  const candidates = entries
    .flatMap((entry, index) => {
      const prior = new Map<string, { priority: number; count: number }>();
      for (const id of entry.ids) {
        const key = cache.get(id);
        if (!key) continue;
        const found = prior.get(key);
        prior.set(key, {
          priority: Math.max(found?.priority ?? 0, priority(id)),
          count: (found?.count ?? 0) + 1,
        });
      }
      return [...prior].map(([key, match]) => ({ index, key, ...match }));
    })
    .sort(
      (left, right) =>
        right.priority - left.priority ||
        right.count - left.count ||
        left.index - right.index,
    );
  const keys = new Map<T, string>();
  const used = new Set<string>();
  for (const candidate of candidates) {
    const entry = entries[candidate.index];
    if (keys.has(entry.item) || used.has(candidate.key)) continue;
    keys.set(entry.item, candidate.key);
    used.add(candidate.key);
  }
  for (const entry of entries) {
    let key = keys.get(entry.item);
    if (!key) {
      key = entry.fallback();
      while (used.has(key)) key += ":split";
      keys.set(entry.item, key);
      used.add(key);
    }
    for (const id of entry.ids) cache.set(id, key);
  }
  return keys;
}

function sameMetadataFields<T extends object>(before: T, after: T) {
  return (Object.keys(after) as (keyof T)[]).every((key) =>
    Object.is(before[key], after[key]),
  );
}
export function sameConversationMetadata(
  before: ReturnType<typeof conversationMetadata>,
  after: ReturnType<typeof conversationMetadata>,
) {
  return (Object.keys(after) as (keyof typeof after)[]).every((key) => {
    if (key === "transcript")
      return (
        before.transcript === after.transcript ||
        (!!before.transcript &&
          !!after.transcript &&
          sameMetadataFields(before.transcript, after.transcript))
      );
    if (key === "childHistory")
      return (
        before.childHistory === after.childHistory ||
        (!!before.childHistory &&
          !!after.childHistory &&
          sameMetadataFields(before.childHistory, after.childHistory))
      );
    return Object.is(before[key], after[key]);
  });
}
const EMPTY_PROPOSALS: NonNullable<AppState["permissionProposals"]> = [];

export function conversationMetadata(state: AppState, provided: boolean) {
  const source = state.transcript;
  return {
    owner: state.authSession?.principal?.owner,
    sessionId: state.sessionId,
    viewMode: state.viewMode,
    conversationWidth: state.conversationWidth,
    resolvedLocale: state.resolvedLocale,
    compactOperation: state.compactOperation,
    retryOperationId: state.retryOperationId,
    pendingSessionCreation: !!state.pendingSessionCreation,
    isCreatingSession: state.isCreatingSession,
    permissionProposals: provided ? EMPTY_PROPOSALS : (state.permissionProposals ?? EMPTY_PROPOSALS),
    historyTruncated: state.historyTruncated,
    executionActive: state.statistics?.activity.execution?.active,
    childHistory:
      state.popup.type === "subagentDetail"
        ? {
            parentId: state.popup.parentId,
            childId: state.popup.childId,
            nextCursor: state.popup.detail?.next_cursor,
          }
        : null,
    transcript: provided
      ? null
      : {
          historyView: source.historyView,
          historyGap: source.historyGap,
          historyTruncated: source.historyTruncated,
          displayCoverage: source.displayCoverage,
          turnLifecycle: source.turnLifecycle,
          inboxActive: source.inboxActive,
          sessionStatus: source.sessionStatus,
          compactionActive: source.compactionActive,
          pendingQuestions: source.pendingQuestions,
          pendingPermission: source.pendingPermission,
        },
  };
}

