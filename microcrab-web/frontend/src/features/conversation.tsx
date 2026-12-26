import { PluginAnswerVariants } from "./plugin-block-variants";
import { isDirectUserSource } from "../client/input-source";
import { CitationConversationProvider } from "./citations/context";
import { ExpandableNotice } from "./ExpandableNotice";
import { PluginBlockSlots } from "../plugins/PluginSidebar";
import type { ConversationRegistry } from "../client/conversation/registry";
import {
  ConversationRegistryProvider,
  useConversationStructure,
  useIsolatedConversationRegistry,
} from "./conversation/registry-context";
import { ComposerNotificationDock } from "./composer/ComposerNotificationDock";
import {
  Fragment,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { useAppDispatch, useAppSelector, useAppStore } from "../state";
import { computeTurns } from "../client";
import { t } from "../i18n";
import type { Transcript } from "../client/types";
import { ComposerStack } from "./composer";
import { WidthHandle } from "./rightRail";
import {
  historyFoldPolicy,
  type HistoryFoldState,
} from "./conversation/historyFoldPolicy";
import {
  historyBranchReplaced,
  presentationIdentity,
  presentationIdentityChanged,
} from "./conversation/presentationIdentity";
import { FloatingScrollButton } from "./conversation/FloatingScrollButton";
import { orderedCards, type CardBoundaries } from "./conversation/orderedCards";
import { groupBlocks, type ConversationItem } from "./conversation/groupBlocks";
import {
  BlockView,
  PermissionReviewPanel,
  type ToolGroupPresentation,
} from "./views";
import { Icon, isBusy, isSubagent, lower, type FeatureBlock } from "./shared";
import { isActiveToolStatus, isTerminalToolStatus } from "./tool-status";

import {
  chunks,
  conversationMetadata,
  retainRenderKeys,
  sameConversationMetadata,
} from "./conversation/layoutHelpers";
import { renderPiece } from "./conversation/SubscribedPiece";
import {
  assistantOutputOperation,
  ConversationActionBar,
} from "./conversation/ConversationActionBar";
import { TurnNavigator, type NavTurn } from "./conversation/TurnNavigator";

type ConversationProps = {
  transcript?: Transcript;
  readOnly?: boolean;
  footer?: ReactNode;
  notices?: ReactNode;
  userLabel?: string;
  sessionId?: string;
};


export function Conversation(props: ConversationProps = {}) {
  const store = useAppStore();
  const local = useIsolatedConversationRegistry(props.transcript);
  const registry = props.transcript ? local : store.conversation;
  const locale = useAppSelector((state) => state.resolvedLocale);
  return (
    <CitationConversationProvider
      transcript={props.transcript}
      sessionId={props.sessionId}
      readOnly={props.readOnly}
    >
      <ConversationRegistryProvider registry={registry} locale={locale}>
        <ConversationList {...props} registry={registry} />
      </ConversationRegistryProvider>
    </CitationConversationProvider>
  );
}

function ConversationList({
  transcript: provided,
  readOnly = false,
  footer,
  notices,
  userLabel,
  sessionId,
  registry,
}: ConversationProps & { registry: ConversationRegistry }) {
  const store = useAppStore();
  const dispatch = useAppDispatch();
  const state = useAppSelector(
    (state) => conversationMetadata(state, !!provided),
    sameConversationMetadata,
  );
  const structureRevision = useConversationStructure(registry);
  const transcript: Transcript = useMemo(
    () =>
      provided ?? {
        ...store.getSnapshot().transcript,
        ...state.transcript,
      },
    [provided, store, state.transcript, structureRevision],
  );
  const viewId = sessionId ?? provided?.blocks[0]?.sessionId ?? state.sessionId;
  const turnPrefix = readOnly ? `child-${viewId}-turn-` : "chat-turn-";
  const cardPositions = useRef<{
    sessionId: string;
    positions: CardBoundaries;
  }>({
    sessionId: viewId ?? "",
    positions: new Map(),
  });
  if (cardPositions.current.sessionId !== viewId) {
    cardPositions.current = { sessionId: viewId ?? "", positions: new Map() };
  }
  const questionKey = JSON.stringify(transcript.pendingQuestions);
  const compactKey = JSON.stringify(state.compactOperation);
  const blocks = useMemo(
    () =>
      orderedCards(
        [...registry.blocks()],
        readOnly ? [] : transcript.pendingQuestions,
        readOnly ? null : state.compactOperation,
        viewId ?? "",
        cardPositions.current.positions,
      ),
    [registry, structureRevision, questionKey, readOnly, compactKey, viewId],
  );
  const [showAll, setShowAll] = useState(false);
  const [foldBoundary, setFoldBoundary] = useState<string | null>(null);
  const [historyWindow, setHistoryWindow] = useState<string | null>(null);
  const [toolExpanded, setToolExpanded] = useState<
    Record<string, { expanded: boolean; revision: number }>
  >({});
  const interactionRevision = useRef(0);
  const readingInteraction = useRef<{ key: string; revision: number } | null>(
    null,
  );
  const markInteraction = (
    key: string,
    revision = ++interactionRevision.current,
  ) => {
    readingInteraction.current = { key, revision };
  };
  const [toolOpen, setToolOpen] = useState<
    Record<string, { open: boolean; revision: number }>
  >({});
  const liveExpanded = useRef(new Set<string>());
  const executingToolCalls = useRef(new Set<string>());
  const autoCollapsed = useRef(new Set<string>());
  const [, setToolDisclosureRevision] = useState(0);
  const toolGroupKeys = useRef(new Map<string, string>());
  const assistantChunkKeys = useRef(new Map<string, string>());
  const nextChunkKey = useRef(0);
  const foldPolicy = useRef<HistoryFoldState>({
    observed: false,
    completionRevision: null,
  });
  const [loadingOlder, setLoadingOlder] = useState(false);
  // Follow changes schedule layout publication; the synchronous ref below
  // owns the follow value used by scroll handlers and reading anchors.
  const [stick, setStick] = useState(true);
  const [active, setActive] = useState(0);
  const scroll = useRef<HTMLElement>(null);
  const following = useRef(true);
  const pauseRevision = useRef(0);
  const jumping = useRef(false);
  const pendingTurn = useRef<number | null>(null);
  const historyLoad = useRef<{ reveal: boolean } | null>(null);
  const revealAll = () => {
    if (historyLoad.current) historyLoad.current.reveal = false;
    historyAnchor.current = null;
    setHistoryWindow(null);
    setShowAll(true);
  };
  const historyAnchor = useRef<{
    scope: string;
    id: string;
    top: number;
    scrollTop: number;
    scrollHeight: number;
  } | null>(null);
  const viewScopeKey = JSON.stringify([
    state.owner,
    state.sessionId,
    readOnly,
    viewId,
  ]);
  const [historyChanged, setHistoryChanged] = useState(false);
  // A history replacement caused by this view's own submission (for example a
  // failed turn superseded by a retry after switching the model) is the
  // continuation the user just asked for, not inspected content disappearing.
  const ownSubmission = useRef(false);
  const ownSubmissionActive = useRef(false);
  // True once the submitted turn itself was observed running. The optimistic
  // "submitting" row disappearing before the Session reports running must not
  // end the own-submission window (a pending model change applies lineage
  // history.reset about 1 s after submit, while the turn is running).
  const ownSubmissionRan = useRef(false);
  const ownSubmissionTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const clearOwnSubmission = () => {
    if (ownSubmissionTimer.current !== null) {
      clearTimeout(ownSubmissionTimer.current);
      ownSubmissionTimer.current = null;
    }
    ownSubmission.current = false;
    ownSubmissionActive.current = false;
    ownSubmissionRan.current = false;
  };
  const previousViewScope = useRef(viewScopeKey);
  const resetHadHistory = useRef(false);
  const historyScopeKey = JSON.stringify([
    viewScopeKey,
    transcript.historyView?.lineage ?? "legacy",
    transcript.historyView?.epoch ?? null,
    transcript.historyResetRevision ?? null,
  ]);
  const historyScope = useRef(historyScopeKey);
  historyScope.current = historyScopeKey;
  const previousPresentation = useRef({
    view: viewScopeKey,
    history: transcript.historyView,
    reset: transcript.historyResetRevision,
    identities: new Map(
      blocks.map((block) => [block.id, presentationIdentity(block)]),
    ),
    // Local optimistic submissions are not canonical history; a lineage reset
    // while only they are visible cannot have removed anything the user read.
    durable: blocks.some((block) => !block.temporary),
  });
  const priorPresentation = previousPresentation.current;
  const authorityReset =
    historyBranchReplaced(priorPresentation.history, transcript.historyView) ||
    (priorPresentation.reset ?? 0) !== (transcript.historyResetRevision ?? 0);
  const changedIdentity = blocks.some((block) => {
    const prior = priorPresentation.identities.get(block.id);
    return prior !== undefined && presentationIdentityChanged(prior, block);
  });
  const presentationRevision = useRef(0);
  if (
    priorPresentation.view !== viewScopeKey ||
    authorityReset ||
    changedIdentity
  ) {
    // Activating an empty Session can change lineage before its first row.
    // Only a replaced transcript can invalidate an existing reading position.
    resetHadHistory.current =
      priorPresentation.identities.size > 0 && priorPresentation.durable;
    presentationRevision.current++;
  }
  const presentationScopeKey = JSON.stringify([
    viewScopeKey,
    presentationRevision.current,
  ]);
  previousPresentation.current = {
    view: viewScopeKey,
    history: transcript.historyView,
    reset: transcript.historyResetRevision,
    identities: new Map(
      blocks.map((block) => [block.id, presentationIdentity(block)]),
    ),
    durable: blocks.some((block) => !block.temporary),
  };
  const presentationScope = useRef(presentationScopeKey);
  const previousScrollTop = useRef(0);
  const bottomIntentUntil = useRef(0);
  const touchY = useRef<number | null>(null);
  const readingAnchor = useRef<{
    scope: string;
    id: string;
    top: number;
  } | null>(null);
  const resetAnchors = useRef<Array<{ messages: string[]; offset: number }>>(
    [],
  );
  const anchorAuthority = useRef(presentationScopeKey);
  const canonicalMessages = (items: FeatureBlock[]) =>
    JSON.stringify(
      items.flatMap((block) => {
        const id = block.messageId ?? block.preview?.canonicalMessageId;
        return id ? [id] : [];
      }),
    );
  // A plugin may insert content inside a retained piece, before its message.
  // Keep the visible message fixed even when the wrapper gains a leading slot.
  const readingTop = (row: HTMLElement) =>
    (row.querySelector(":scope > article.block") ?? row).getBoundingClientRect().top;
  const captureReadingAnchor = (preserve = false) => {
    const host = scroll.current;
    if (!host || host.clientHeight === 0) return;
    if (following.current) {
      readingAnchor.current = null;
      return;
    }
    const top = host.getBoundingClientRect().top;
    if (anchorAuthority.current === presentationScopeKey)
      resetAnchors.current = [
        ...host.querySelectorAll<HTMLElement>("[data-canonical-messages]"),
      ]
        .map((node) => ({
          messages: JSON.parse(
            node.dataset.canonicalMessages ?? "[]",
          ) as string[],
          offset: node.getBoundingClientRect().top - top,
        }))
        .filter((anchor) => anchor.messages.length > 0)
        .sort((left, right) => Math.abs(left.offset) - Math.abs(right.offset));
    const rows = [
      ...host.querySelectorAll<HTMLElement>(
        "[data-history-id], [data-reading-id]",
      ),
    ];
    const anchor = readingAnchor.current;
    if (
      preserve &&
      anchor?.scope === viewScopeKey &&
      rows.some(
        (node) =>
          (node.dataset.readingId ?? node.dataset.historyId) === anchor.id,
      )
    )
      return;
    previousScrollTop.current = host.scrollTop;
    const visibleRows = rows.filter(
      (node) => node.getBoundingClientRect().bottom > top,
    );
    const row =
      visibleRows
        .filter((node) => node.getBoundingClientRect().top <= top + 80)
        .at(-1) ?? visibleRows[0];
    readingAnchor.current = row
      ? {
          scope: viewScopeKey,
          id: row.dataset.readingId ?? row.dataset.historyId!,
          top: readingTop(row) - top,
        }
      : null;
  };
  const restoreReadingAnchor = () => {
    const host = scroll.current;
    const anchor = readingAnchor.current;
    if (
      !host ||
      host.clientHeight === 0 ||
      !anchor ||
      anchor.scope !== viewScopeKey
    )
      return;
    const row = [
      ...host.querySelectorAll<HTMLElement>(
        "[data-history-id], [data-reading-id]",
      ),
    ].find(
      (node) =>
        (node.dataset.readingId ?? node.dataset.historyId) === anchor.id,
    );
    if (row) {
      // A user may move the viewport before the native scroll callback runs.
      // Compensation writes update previousScrollTop synchronously, so only an
      // unobserved movement changes the user's requested reading offset here.
      // Content replacement can clamp the old scroll position to a smaller
      // maximum before the browser dispatches scroll. Only movement beyond that
      // passive clamp changes the user's requested reading offset.
      const prior = Math.min(
        previousScrollTop.current,
        Math.max(0, host.scrollHeight - host.clientHeight),
      );
      anchor.top -= host.scrollTop - prior;
      const delta =
        readingTop(row) - host.getBoundingClientRect().top - anchor.top;
      if (Math.abs(delta) > 0.5) host.scrollTop += delta;
      previousScrollTop.current = host.scrollTop;
    }
  };
  // Layout scrolling and browser anchoring are effects of content updates, not
  // consent to resume following. Only a user bottom gesture/send can do that.
  useLayoutEffect(() => {
    // The anchor was measured before disclosure. Preserve that same node/offset
    // after the body mounts instead of replacing it with the toggled row.
    if (!following.current) restoreReadingAnchor();
    else followLatest();
    captureReadingAnchor(true);
  });
  const followLatest = () => {
    const host = scroll.current;
    if (!host || host.clientHeight === 0 || !following.current) return;
    for (const body of host.querySelectorAll<HTMLElement>(
      '.think-card[data-expanded="true"][data-streaming="true"] .think-content',
    ))
      body.scrollTop = body.scrollHeight;
    host.scrollTop = host.scrollHeight;
    previousScrollTop.current = host.scrollTop;
  };
  useLayoutEffect(() => {
    const host = scroll.current;
    const inner = host?.querySelector(".transcript-inner");
    const footerWrap = host?.querySelector<HTMLElement>(
      ".conversation-input-outer-wrap",
    );
    if (!host || !inner) return;
    const publishComposerHeight = () => {
      const height = footerWrap ? `${footerWrap.offsetHeight}px` : "0px";
      host.style.setProperty("--composer-height", height);
      host.parentElement?.style.setProperty("--composer-height", height);
    };
    publishComposerHeight();
    const sync = () => {
      publishComposerHeight();
      if (host.clientHeight === 0) return;
      if (following.current) followLatest();
      else {
        bottomIntentUntil.current = 0;
        restoreReadingAnchor();
      }
      captureReadingAnchor(true);
    };
    // The sticky footer lives inside the scroller; observe it so composer/dock
    // growth keeps follow mode pinned and updates scroll-padding-bottom.
    const observer = new ResizeObserver(sync);
    observer.observe(inner);
    observer.observe(host);
    if (footerWrap) observer.observe(footerWrap);
    const observed = new WeakSet<Element>();
    const observeThinking = () => {
      // The capped scroll host stops resizing at 480px. Observe its actual
      // Markdown instead, including delayed code/media layout changes.
      for (const content of inner.querySelectorAll(
        ".think-content > .markdown-body",
      )) {
        if (observed.has(content)) continue;
        observed.add(content);
        observer.observe(content);
      }
    };
    observeThinking();
    let frame: number | undefined;
    const changed = () => {
      if (frame !== undefined) return;
      // Registry content notifications precede the subscribed piece's commit.
      // Read the rendered content on the next frame without rerendering the list.
      frame = requestAnimationFrame(() => {
        frame = undefined;
        observeThinking();
        sync();
      });
    };
    const unsubscribe = registry
      .blocks()
      .filter((block) => block.kind === "reasoning")
      .map((block) => registry.subscribe(block.id, changed));
    return () => {
      observer.disconnect();
      unsubscribe.forEach((dispose) => dispose());
      if (frame !== undefined) cancelAnimationFrame(frame);
    };
  }, [presentationScopeKey, structureRevision, stick]);
  const pauseForReading = () => {
    pauseRevision.current++;
    bottomIntentUntil.current = 0;
    jumping.current = false;
    following.current = false;
    setStick(false);
    captureReadingAnchor();
  };
  useEffect(() => {
    const selected = () => {
      const selection = window.getSelection();
      if (
        selection &&
        !selection.isCollapsed &&
        selection.anchorNode &&
        scroll.current?.contains(selection.anchorNode)
      )
        pauseForReading();
    };
    document.addEventListener("selectionchange", selected);
    return () => document.removeEventListener("selectionchange", selected);
  }, [presentationScopeKey]);
  const resumeFollowing = () => {
    setHistoryChanged(false);
    following.current = true;
    readingAnchor.current = null;
    setStick(true);
    const host = scroll.current;
    if (host) host.scrollTop = host.scrollHeight;
  };
  const submissionIntent = () => {
    clearOwnSubmission();
    ownSubmission.current = true;
    ownSubmissionTimer.current = setTimeout(() => {
      ownSubmissionTimer.current = null;
      if (!ownSubmissionRan.current) clearOwnSubmission();
    }, 8000);
    const revision = pauseRevision.current;
    const scope = historyScopeKey;
    return () => {
      if (
        revision === pauseRevision.current &&
        scope === historyScope.current
      )
        resumeFollowing();
      else if (ownSubmission.current) {
        // The replacement landed before admission; follow the continuation.
        resumeFollowing();
      }
    };
  };
  const requestBottomFollow = () => {
    bottomIntentUntil.current = performance.now() + 1500;
    const host = scroll.current;
    if (host && host.scrollHeight - host.scrollTop - host.clientHeight <= 35) {
      bottomIntentUntil.current = 0;
      resumeFollowing();
    }
  };
  const navTurns: NavTurn[] = useMemo(
    () =>
      computeTurns({ ...transcript, blocks })
        .filter((t) => t.userIndex != null && blocks[t.userIndex])
        .map((t, index) => {
          const b = blocks[t.userIndex];
          return {
            index,
            blockId: b.id,
            block: b,
          };
        }),
    [blocks, transcript.historyView, state.resolvedLocale],
  );
  const execution = !provided && !readOnly ? state.executionActive : false;
  const completion = transcript.turnLifecycle?.completionRevision ?? null;
  const foldingBusy =
    (transcript.turnLifecycle?.activeOperationIds.length ?? 0) > 0 ||
    transcript.inboxActive === true ||
    isBusy(transcript) ||
    ["running", "thinking"].includes(lower(transcript.sessionStatus)) ||
    transcript.compactionActive === true ||
    transcript.slashPending === true ||
    transcript.controlModelActivity != null ||
    execution === true;
  useEffect(() => {
    const eligible =
      navTurns.length > 2 || (navTurns.length > 1 && blocks.length > 30);
    const boundary = eligible
      ? (navTurns[Math.max(0, navTurns.length - 2)]?.blockId ?? null)
      : null;
    const decision = historyFoldPolicy(foldPolicy.current, {
      hasBlocks: blocks.length > 0,
      busy: foldingBusy,
      completionRevision: completion,
      following: following.current,
      showAll,
      failed: blocks.some(
        (block) => block.stream === "error" || block.payload.failure,
      ),
    });
    foldPolicy.current = decision.state;
    if (decision.fold) setFoldBoundary(boundary);
  }, [completion, blocks, navTurns, showAll, foldingBusy]);
  const boundary = historyWindow ??
    (showAll || (!readOnly && transcript.pendingQuestions.length > 0)
      ? null
      : foldBoundary);
  const firstCard = blocks.findIndex((block) => block.kind === "question");
  const boundaryIndex = boundary === null
    ? 0
    : Math.max(0, blocks.findIndex((block) => block.id === boundary));
  const first = firstCard < 0 ? boundaryIndex : Math.min(firstCard, boundaryIndex);
  const hiddenIds = new Set(blocks.slice(0, first).map((block) => block.id));
  const hiddenTurns = navTurns.filter((turn) => hiddenIds.has(turn.blockId)).length;
  const visible = useMemo(() => blocks.slice(first), [blocks, first]);
  // Content updates notify pieces; only structure and overlays regroup.
  const stream = useMemo(() => chunks(groupBlocks(visible)), [visible]);
  const turnKey = (block: FeatureBlock) => {
    const position = block.position ?? block.preview;
    return position?.epoch != null && position.turn != null
      ? `${position.epoch}:${position.turn}`
      : null;
  };
  const nativeCallKey = (block: FeatureBlock) => {
    const position = block.position ?? block.preview;
    const call = block.callId ?? block.tool?.callId ?? block.tool?.id;
    return position &&
      [position.epoch, position.turn, position.round].every(
        Number.isSafeInteger,
      ) &&
      typeof call === "string" &&
      call
      ? `${position.epoch}:${position.turn}:${position.round}:${call}`
      : `row:${block.id}`;
  };
  // Keep the disclosure owner for a streamed slot once it gains a call id.
  // The exact native row and scoped slot prove this upgrade; a coincidentally
  // reused call id on a replaced branch does not.
  const toolSlots = useRef(new Map<string, { identity: string; key: string }>());
  if (priorPresentation.view !== viewScopeKey || authorityReset)
    toolSlots.current.clear();
  const nextToolSlots = new Map<string, { identity: string; key: string }>();
  const canonicalTools = new Map<string, string>();
  // A restored page and incoming graph rows can share call coordinates. Give
  // surviving rows first claim even when an earlier page is prepended. Sharing
  // a key would transfer disclosure and remount entire answers on every render.
  const newTools: FeatureBlock[] = [];
  for (const block of blocks) {
    if (block.kind !== "tool") continue;
    const prior = toolSlots.current.get(block.id);
    if (!prior || presentationIdentityChanged(prior.identity, block)) {
      newTools.push(block);
      continue;
    }
    const identity = presentationIdentity(block);
    nextToolSlots.set(block.id, { identity, key: prior.key });
    canonicalTools.set(prior.key, identity);
  }
  for (const block of newTools) {
    const candidate = nativeCallKey(block);
    const key = canonicalTools.has(candidate) ? `row:${block.id}` : candidate;
    const identity = presentationIdentity(block);
    nextToolSlots.set(block.id, { identity, key });
    canonicalTools.set(key, identity);
  }
  toolSlots.current = nextToolSlots;
  const callKey = (block: FeatureBlock) =>
    nextToolSlots.get(block.id)?.key ?? nativeCallKey(block);
  const previousCanonicalTools = useRef(canonicalTools);
  const survivingCalls = new Set(
    [...canonicalTools]
      .filter(
        ([key, identity]) =>
          previousCanonicalTools.current.get(key) === identity,
      )
      .map(([key]) => key),
  );
  useLayoutEffect(() => {
    previousCanonicalTools.current = canonicalTools;
  });
  if (presentationScope.current !== presentationScopeKey) {
    presentationScope.current = presentationScopeKey;
    for (const calls of [executingToolCalls.current, autoCollapsed.current])
      for (const id of calls)
        if (previousViewScope.current !== viewScopeKey || !survivingCalls.has(id))
          calls.delete(id);
    for (const keys of [toolGroupKeys.current, assistantChunkKeys.current])
      for (const key of keys.keys())
        if (
          previousViewScope.current !== viewScopeKey ||
          (key.startsWith("call:")
            ? !survivingCalls.has(key.slice(5))
            : !blocks.some(
                (block) =>
                  key === `block:${block.id}` &&
                  priorPresentation.identities.get(block.id) ===
                    presentationIdentity(block),
              ))
        )
          keys.delete(key);
  }
  const blockKey = (block: FeatureBlock) =>
    block.kind === "tool" ? `call:${callKey(block)}` : `block:${block.id}`;
  const recordReadingInteraction = (target: EventTarget) => {
    const element = target instanceof Element ? target : null;
    const owner = element?.closest<HTMLElement>("[data-interaction-key]");
    const key = owner?.dataset.interactionKey;
    if (!key) return;
    const revision = ++interactionRevision.current;
    markInteraction(key, revision);
    // Body focus/selection can move back to B after A was last toggled. Only an
    // already rendered open row may refresh its open intent; closed rows/groups
    // are never reopened by focus or by an old native reading witness.
    if (owner?.dataset.expanded !== "true") return;
    const block = blocks.find(
      (candidate) => candidate.kind === "tool" && blockKey(candidate) === key,
    );
    if (!block || !toolOpen[callKey(block)]?.open) return;
    const id = callKey(block);
    setToolOpen((previous) =>
      previous[id]?.open
        ? {
            ...previous,
            [id]: { open: true, revision },
          }
        : previous,
    );
    setToolExpanded((previous) => ({
      ...previous,
      [id]: { expanded: true, revision },
    }));
  };
  const interactionPriority = (id: string) => {
    const call = id.startsWith("call:") ? id.slice(5) : null;
    const revision = Math.max(
      call ? (toolExpanded[call]?.revision ?? 0) : 0,
      call ? (toolOpen[call]?.revision ?? 0) : 0,
      readingInteraction.current?.key === id
        ? readingInteraction.current.revision
        : 0,
    );
    return revision * 2 + (readingInteraction.current?.key === id ? 1 : 0);
  };
  const chunkKeys = retainRenderKeys(
    stream
      .filter((chunk) => chunk.assistant)
      .map((chunk) => ({
        item: chunk,
        ids: chunk.items.flatMap((item) => item.blocks.map(blockKey)),
        fallback: () => `assistant-chunk:${nextChunkKey.current++}`,
      })),
    assistantChunkKeys.current,
    interactionPriority,
  );
  const toolItems = stream
    .flatMap((chunk) => chunk.items)
    .filter((item) => item.type === "tools");
  const groupKeys = retainRenderKeys(
    toolItems.map((item) => ({
      item,
      ids: item.blocks.map(blockKey),
      fallback: () => `tools:${callKey(item.blocks[0])}`,
    })),
    toolGroupKeys.current,
    interactionPriority,
  );
  const toolGroupCounts = new Map<string | null, number>();
  for (const item of toolItems) {
    const scope = turnKey(item.blocks[0]);
    toolGroupCounts.set(scope, (toolGroupCounts.get(scope) ?? 0) + 1);
  }
  const latestPosition = [...blocks]
    .reverse()
    .find((block) => turnKey(block) != null);
  const activeTurn = latestPosition && turnKey(latestPosition);
  const toolPresentation = (
    item: ConversationItem,
  ): ToolGroupPresentation | undefined => {
    if (item.type !== "tools") return undefined;
    const scope = turnKey(item.blocks[0]);
    const current =
      scope != null &&
      scope === activeTurn &&
      (transcript.inboxActive === true || isBusy(transcript));
    const ids = item.blocks.map(callKey);
    if (current)
      for (const id of ids)
        if (!autoCollapsed.current.has(id)) liveExpanded.current.add(id);
    const explicit = ids
      .map((id) => toolExpanded[id])
      .filter((choice) => choice !== undefined)
      .sort((left, right) => right.revision - left.revision)[0];
    // The history summary counts distinct native call IDs per turn. Multiple
    // mounted rows for the same call do not prove that another call loaded.
    const loaded = new Set(
      blocks
        .filter(
          (block) =>
            block.kind === "tool" && block.role === "assistant" &&
            !isSubagent(block) && turnKey(block) === scope,
        )
        .map((block) => block.callId ?? block.tool?.callId)
        .filter(Boolean),
    ).size;
    const summary = transcript.historyView?.turns.find(
      (turn) => `${turn.epoch}:${turn.turn}` === scope,
    );
    const partial =
      transcript.historyGap === true ||
      (summary
        ? loaded < summary.ordinary_tool_calls
        : transcript.historyTruncated === true);
    const opened = item.blocks
      .filter((block) => toolOpen[callKey(block)]?.open)
      .sort(
        (left, right) =>
          toolOpen[callKey(right)].revision - toolOpen[callKey(left)].revision,
      )[0];
    const expanded =
      explicit?.expanded ?? ids.some((id) => liveExpanded.current.has(id));
    return {
      expanded,
      grouped: (toolGroupCounts.get(scope) ?? 0) > 1,
      partial,
      rowKey: blockKey,
      openId: opened?.id ?? null,
      onStatusesObserved: (statuses, group) => {
        // Status-only updates notify the group without rerendering this list.
        statuses.forEach((status, index) => {
          if (isActiveToolStatus(status))
            executingToolCalls.current.add(ids[index]);
        });
        if (
          !statuses.every(isTerminalToolStatus) ||
          !ids.some((id) => executingToolCalls.current.has(id))
        ) return;
        for (const id of ids) executingToolCalls.current.delete(id);
        if (partial || explicit?.expanded || (expanded && opened)) return;

        const document = group.ownerDocument;
        const focusedRow = document.activeElement?.closest("[data-interaction-key]");
        if (focusedRow && group.contains(focusedRow)) return;
        const selection = document.getSelection();
        if (selection && !selection.isCollapsed)
          for (let index = 0; index < selection.rangeCount; index++)
            if (selection.getRangeAt(index).intersectsNode(group)) return;

        for (const id of ids) {
          liveExpanded.current.delete(id);
          autoCollapsed.current.add(id);
        }
        if (expanded) setToolDisclosureRevision((revision) => revision + 1);
      },
      onExpandedChange: (expanded) => {
        revealAll();
        const revision = ++interactionRevision.current;
        markInteraction(blockKey(opened ?? item.blocks[0]), revision);
        setToolExpanded((previous) => ({
          ...previous,
          ...Object.fromEntries(ids.map((id) => [id, { expanded, revision }])),
        }));
      },
      onOpenChange: (id) => {
        revealAll();
        const revision = ++interactionRevision.current;
        const selected = item.blocks.find((block) => block.id === id);
        const interacted = selected ?? opened;
        if (interacted) markInteraction(blockKey(interacted), revision);
        if (selected)
          setToolExpanded((previous) => ({
            ...previous,
            [callKey(selected)]: { expanded: true, revision },
          }));
        setToolOpen((previous) => ({
          ...previous,
          ...Object.fromEntries(
            item.blocks.map((block) => [
              callKey(block),
              { open: block.id === id, revision },
            ]),
          ),
        }));
      },
    };
  };
  const canLoadRemote = readOnly
    ? state.childHistory?.parentId === state.sessionId &&
      state.childHistory?.childId === viewId &&
      state.childHistory?.nextCursor != null
    : !provided && state.historyTruncated;
  const canLoadEarlier = canLoadRemote || (!readOnly && first > 0);
  const loadOlder = async () => {
    if (historyLoad.current || (hiddenTurns === 0 && !canLoadEarlier)) return;
    const host = scroll.current;
    if (!host || host.clientHeight === 0) return;
    const rows = [...host.querySelectorAll<HTMLElement>("[data-history-id]")];
    const top = host.getBoundingClientRect().top;
    const row = rows.find(
      (node) =>
        node.getBoundingClientRect().bottom > top &&
        ![...node.querySelectorAll<HTMLElement>("[data-history-id]")].some(
          (child) => child.getBoundingClientRect().bottom > top,
        ),
    );
    historyAnchor.current = row
      ? {
          scope: historyScopeKey,
          id: row.dataset.historyId!,
          top: row.getBoundingClientRect().top,
          scrollTop: host.scrollTop,
          scrollHeight: host.scrollHeight,
        }
      : null;
    pauseRevision.current++;
    following.current = false;
    jumping.current = false;
    setStick(false);
    const scope = historyScopeKey;
    const request = { reveal: true };
    historyLoad.current = request;
    setLoadingOlder(true);
    try {
      if (readOnly) {
        if (hiddenTurns === 0) await dispatch({ type: "LoadEarlierChildMessages" });
        if (historyScope.current === scope) setShowAll(true);
      } else if (hiddenTurns > 0) {
        setHistoryWindow(navTurns[hiddenTurns - 1].blockId);
      } else if (!canLoadRemote) {
        setHistoryWindow(null);
        setShowAll(true);
      } else {
        // Keep intermediate pages resident but outside the reading window.
        setHistoryWindow(blocks[first]?.id ?? null);
        const result: { turnMessageId: string | null } | undefined = await dispatch({
          type: "LoadEarlier",
          untilUserTurn: true,
        });
        if (!result || !request.reveal || historyLoad.current !== request ||
            historyScope.current !== scope)
          return;
        if (result.turnMessageId === null) {
          setHistoryWindow(null);
          setShowAll(true);
        } else {
          const user = registry.blocks().find((block) =>
            block.messageId === result.turnMessageId &&
            block.role === "user" && isDirectUserSource(block.payload.source),
          );
          if (user) setHistoryWindow(user.id);
        }
      }
    } finally {
      if (historyLoad.current === request) {
        historyLoad.current = null;
        setLoadingOlder(false);
      }
    }
  };
  useLayoutEffect(() => {
    const anchor = historyAnchor.current;
    const host = scroll.current;
    if (!anchor || !host) return;
    if (anchor.scope !== historyScopeKey) {
      historyAnchor.current = null;
      return;
    }
    const row = [
      ...host.querySelectorAll<HTMLElement>("[data-history-id]"),
    ].find((node) => node.dataset.historyId === anchor.id);
    if (row) host.scrollTop += row.getBoundingClientRect().top - anchor.top;
    else
      host.scrollTop =
        anchor.scrollTop + host.scrollHeight - anchor.scrollHeight;
    previousScrollTop.current = host.scrollTop;
    historyAnchor.current = null;
  }, [visible[0]?.id, showAll, historyScopeKey]);
  const anchors = new Map(
    navTurns.map((t) => [t.blockId, `${turnPrefix}${t.index}`]),
  );
  const turnNodes = () =>
    Array.from(
      scroll.current?.querySelectorAll<HTMLElement>("[id]") ?? [],
    ).filter((node) => node.id.startsWith(turnPrefix));
  const updateActive = () => {
    const element = scroll.current;
    if (!element) return;
    const nodes = turnNodes();
    if (!nodes.length) return;
    const distance =
      element.scrollHeight - element.scrollTop - element.clientHeight;
    let next = Number(nodes[0].id.slice(turnPrefix.length));
    if (distance <= 40)
      next = Number(nodes[nodes.length - 1].id.slice(turnPrefix.length));
    else
      for (const node of nodes) {
        if (
          node.getBoundingClientRect().top <=
          element.getBoundingClientRect().top + 120
        )
          next = Number(node.id.slice(turnPrefix.length));
        else break;
      }
    setActive(next);
  };
  const toBottom = () => {
    setHistoryChanged(false);
    const element = scroll.current;
    if (!element) return;
    following.current = true;
    setStick(true);
    jumping.current = true;
    element.scrollTo({ top: element.scrollHeight, behavior: "smooth" });
    const pin = () => {
      const current = scroll.current;
      if (!jumping.current || !current) return;
      const gap =
        current.scrollHeight - current.scrollTop - current.clientHeight;
      // Content or footer height can change before the smooth scroll settles.
      if (gap > 1) current.scrollTop = current.scrollHeight;
      jumping.current = false;
      following.current = true;
      setStick(true);
      updateActive();
    };
    element.addEventListener("scrollend", pin, { once: true });
    window.setTimeout(pin, 700);
  };
  useLayoutEffect(() => {
    historyLoad.current = null;
    historyAnchor.current = null;
    setHistoryWindow(null);
    setLoadingOlder(false);
  }, [historyScopeKey]);
  useLayoutEffect(() => {
    const changedView = previousViewScope.current !== viewScopeKey;
    const hadHistory = resetHadHistory.current;
    previousViewScope.current = viewScopeKey;
    resetHadHistory.current = false;
    previousScrollTop.current = scroll.current?.scrollTop ?? 0;
    readingAnchor.current = null;
    bottomIntentUntil.current = 0;
    jumping.current = false;
    if (changedView) {
      clearOwnSubmission();
    }
    if (changedView || !hadHistory || ownSubmission.current) {
      setShowAll(false);
      following.current = true;
      setStick(true);
      setHistoryChanged(false);
    } else {
      // A new canonical authority revokes row identities, not user consent to
      // follow. Coordinates/call ids can be reused by a different branch.
      pauseRevision.current++;
      following.current = false;
      setStick(false);
      setHistoryChanged(true);
      const host = scroll.current;
      if (host) {
        const rows = [
          ...host.querySelectorAll<HTMLElement>("[data-canonical-messages]"),
        ];
        for (const anchor of resetAnchors.current) {
          const survivor = rows.find((node) => {
            const ids = JSON.parse(
              node.dataset.canonicalMessages ?? "[]",
            ) as string[];
            return anchor.messages.some((id) => ids.includes(id));
          });
          if (survivor) {
            host.scrollTop +=
              survivor.getBoundingClientRect().top -
              host.getBoundingClientRect().top -
              anchor.offset;
            break;
          }
        }
      }
    }
    setFoldBoundary(null);
    const keep = (key: string) =>
      !changedView && hadHistory && survivingCalls.has(key);
    setToolExpanded((previous) =>
      Object.fromEntries(Object.entries(previous).filter(([key]) => keep(key))),
    );
    setToolOpen((previous) =>
      Object.fromEntries(Object.entries(previous).filter(([key]) => keep(key))),
    );
    liveExpanded.current.clear();
    interactionRevision.current = 0;
    readingInteraction.current = null;
    foldPolicy.current = { observed: false, completionRevision: null };
    setLoadingOlder(false);
    pendingTurn.current = null;
    anchorAuthority.current = presentationScopeKey;
    captureReadingAnchor();
  }, [presentationScopeKey]);
  useEffect(() => {
    if (pendingTurn.current != null && showAll && !historyWindow) {
      turnNodes()
        .find((node) => node.id === `${turnPrefix}${pendingTurn.current}`)
        ?.scrollIntoView();
      pendingTurn.current = null;
      captureReadingAnchor();
    } else if (following.current && scroll.current)
      scroll.current.scrollTop = scroll.current.scrollHeight;
    updateActive();
  }, [
    transcript,
    blocks,
    blocks.length,
    blocks.at(-1)?.payload.text,
    showAll,
    historyWindow,
    state.viewMode,
  ]);
  useEffect(() => {
    if (!ownSubmission.current) return;
    const pending = blocks.some(
      (block) => block.temporary && block.submissionStatus === "submitting",
    );
    const uncertain = blocks.some(
      (block) => block.temporary && block.submissionStatus === "unknown",
    );
    if (isBusy(transcript)) {
      if (ownSubmissionTimer.current !== null) {
        clearTimeout(ownSubmissionTimer.current);
        ownSubmissionTimer.current = null;
      }
      ownSubmissionActive.current = true;
      ownSubmissionRan.current = true;
      return;
    }
    if (pending) {
      ownSubmissionActive.current = true;
      return;
    }
    if (uncertain && !ownSubmissionRan.current) {
      clearOwnSubmission();
      return;
    }
    if (ownSubmissionActive.current && ownSubmissionRan.current) {
      // The submitted turn settled: the continuation window is over.
      clearOwnSubmission();
      setHistoryChanged(false);
    }
  }, [transcript, blocks]);
  useEffect(
    () => () => {
      if (ownSubmissionTimer.current !== null) {
        clearTimeout(ownSubmissionTimer.current);
        ownSubmissionTimer.current = null;
      }
    },
    [],
  );
  const navigate = (index: number) => {
    readingAnchor.current = null;
    bottomIntentUntil.current = 0;
    jumping.current = false;
    pauseRevision.current++;
    following.current = false;
    setStick(false);
    setActive(index);
    pendingTurn.current = index;
    if (!showAll || historyWindow) revealAll();
    else {
      turnNodes()
        .find((node) => node.id === `${turnPrefix}${index}`)
        ?.scrollIntoView();
      pendingTurn.current = null;
      captureReadingAnchor();
    }
  };
  const inComposerFooter = (target: EventTarget | null) =>
    target instanceof Element &&
    target.closest(".conversation-input-outer-wrap") !== null;
  const inScrollableComposerChild = (target: EventTarget | null) => {
    if (!(target instanceof Element)) return false;
    const scrollable = target.closest<HTMLElement>(
      ".conversation-input-outer-wrap textarea, .composer-notification-dock, .conversation-permission-footer, .queue-dock-list",
    );
    return (
      scrollable !== null && scrollable.scrollHeight > scrollable.clientHeight
    );
  };
  return (
    <div
      className="transcript-wrap"
      style={
        {
          "--chat-content-width": `${state.conversationWidth}px`,
        } as CSSProperties
      }
    >
      <WidthHandle side="left" />
      <WidthHandle side="right" />
      <section
        ref={scroll}
        id={readOnly ? `child-transcript-${viewId}` : "conversation-transcript"}
        className="transcript"
        data-following={stick}
        data-history-epoch={transcript.historyView?.epoch}
        onPointerDownCapture={(event) => {
          if (!inComposerFooter(event.target))
            recordReadingInteraction(event.target);
        }}
        onFocusCapture={(event) => {
          if (inComposerFooter(event.target)) return;
          recordReadingInteraction(event.target);
          if ((event.target as HTMLElement).closest(".transcript-inner"))
            pauseForReading();
        }}
        onClickCapture={(event) => {
          if (inComposerFooter(event.target)) return;
          const target = event.target as HTMLElement;
          if (
            target.closest(
              ".transcript-inner [aria-expanded], .transcript-inner .think-header",
            )
          ) {
            bottomIntentUntil.current = 0;
            jumping.current = false;
            pauseRevision.current++;
            following.current = false;
            captureReadingAnchor();
            setStick(false);
          }
        }}
        onPointerDown={(event) => {
          // Includes dragging the native scrollbar; clicks on disclosure controls
          // are handled separately and never count as a bottom gesture.
          if (event.target === event.currentTarget)
            bottomIntentUntil.current = performance.now() + 1500;
          else if ((event.target as HTMLElement).matches(".think-content"))
            pauseForReading();
        }}
        onTouchStart={(event) => {
          if (inComposerFooter(event.target)) {
            touchY.current = null;
            return;
          }
          touchY.current = event.touches[0]?.clientY ?? null;
        }}
        onTouchMove={(event) => {
          if (inComposerFooter(event.target)) return;
          const nextY = event.touches[0]?.clientY;
          if (nextY == null || touchY.current == null) return;
          if (nextY < touchY.current) requestBottomFollow();
          else if (nextY > touchY.current) {
            bottomIntentUntil.current = 0;
            pauseRevision.current++;
            following.current = false;
            jumping.current = false;
            setStick(false);
          }
          touchY.current = nextY;
        }}
        onKeyDown={(event) => {
          if (
            inComposerFooter(event.target) ||
            (event.target as HTMLElement).closest(
              "input, textarea, [contenteditable=true]",
            )
          )
            return;
          if (
            ["End", "PageDown", "ArrowDown", " "].includes(event.key) &&
            !(event.key === " " && event.shiftKey)
          )
            requestBottomFollow();
          else if (
            ["Home", "PageUp", "ArrowUp"].includes(event.key) ||
            (event.key === " " && event.shiftKey)
          ) {
            bottomIntentUntil.current = 0;
            pauseRevision.current++;
            following.current = false;
            jumping.current = false;
            setStick(false);
          }
        }}
        onWheel={(e) => {
          if (inScrollableComposerChild(e.target)) return;
          if (e.deltaY > 0) requestBottomFollow();
          if (e.deltaY < 0) {
            bottomIntentUntil.current = 0;
            jumping.current = false;
            pauseRevision.current++;
            following.current = false;
            setStick(false);
            if (e.currentTarget.scrollTop <= 48) void loadOlder();
          }
        }}
        onScroll={(e) => {
          if (e.target !== e.currentTarget) return;
          const el = e.currentTarget;
          // Growth can deliver scroll before ResizeObserver pins the new bottom.
          // A gap is a layout fact, not a new reading gesture. Also account for
          // passive clamping when content shrinks below the old scroll position.
          const priorTop = Math.min(
            previousScrollTop.current,
            Math.max(0, el.scrollHeight - el.clientHeight),
          );
          const moved = el.scrollTop !== priorTop;
          const movingUp = el.scrollTop < priorTop;
          previousScrollTop.current = el.scrollTop;
          if (movingUp && el.scrollTop <= 48) void loadOlder();
          const gap = el.scrollHeight - el.scrollTop - el.clientHeight;
          if (jumping.current) {
            if (gap <= 1) {
              jumping.current = false;
              following.current = true;
              setStick(true);
            }
            updateActive();
            return;
          }
          const atBottom = gap <= 35;
          const userBottom =
            atBottom &&
            !movingUp &&
            performance.now() < bottomIntentUntil.current;
          if (userBottom) bottomIntentUntil.current = 0;
          const nextFollow = userBottom || (following.current && !movingUp);
          if (following.current && !nextFollow) pauseRevision.current++;
          following.current = nextFollow;
          setStick(following.current);
          captureReadingAnchor(!moved);
          updateActive();
        }}
      >
        {!readOnly && (
          <div className="transcript-creation-status" role="status" aria-atomic="true">
            {(state.isCreatingSession || state.pendingSessionCreation) && (
              <div className="session-waiting-banner">
                {!state.pendingSessionCreation?.stopped && <Icon
                  name="spinner"
                  size={16}
                  className="animate-spin"
                  strokeWidth="2.5"
                  aria-hidden="true"
                />}
                <div>
                  <strong className="output-notice-heading">
                    {t(state.pendingSessionCreation?.stopped ? "conversation.creationStopped" :
                      state.pendingSessionCreation ? "conversation.creatingTitle" : "conversation.connectingTitle")}
                  </strong>
                  <div className="output-notice-content">
                    {state.pendingSessionCreation?.stopped ?? t(state.pendingSessionCreation ? "conversation.creating" : "conversation.connecting")}
                  </div>
                  {state.pendingSessionCreation?.operationId && (
                    <button className="creation-action" data-testid="leave-creation"
                      onClick={() => dispatch({ type: "LeaveCreation" })}>
                      {t("conversation.leaveCreation")}
                    </button>
                  )}
                </div>
              </div>
            )}
          </div>
        )}
        <div className="transcript-inner" aria-live="polite">
          {historyChanged && (
            <ExpandableNotice
              className="child-content-notice"
              tone="neutral"
              marker="none"
              role="status"
              data-testid="history-reading-changed"
              text={t("conversation.inspectionChanged")}
            />
          )}
          {notices}
          {(transcript.displayCoverage === "unavailable" ||
            transcript.displayCoverage === "missing") && (
            <ExpandableNotice
              className="transcript-history-fold-banner transcript-status-notice"
              tone={
                transcript.displayCoverage === "unavailable"
                  ? "warn"
                  : "neutral"
              }
              role="status"
              data-testid="conversation-display-coverage"
              text={t(
                transcript.displayCoverage === "unavailable"
                  ? "conversation.displayUnavailable"
                  : "conversation.displayMissing",
              )}
            />
          )}
          {transcript.historyGap && (
            <ExpandableNotice
              className="transcript-history-fold-banner transcript-status-notice"
              tone="neutral"
              role="status"
              data-testid="conversation-history-gap"
              text={t("conversation.historyGap")}
            />
          )}
          {hiddenTurns === 0 && canLoadEarlier && (
            <div className="transcript-history-fold-banner">
              <button
                className="transcript-history-fold-btn"
                type="button"
                disabled={loadingOlder}
                onClick={() => void loadOlder()}
                data-testid="conversation-load-earlier"
              >
                <Icon name="clock" />
                <span>
                  {t(
                    loadingOlder
                      ? "conversation.loadingEarlier"
                      : "conversation.loadEarlier",
                  )}
                </span>
              </button>
            </div>
          )}
          {hiddenTurns > 0 && (
            <div className="transcript-history-fold-banner">
              <button
                className="transcript-history-fold-btn"
                type="button"
                onClick={() => void loadOlder()}
              >
                <Icon name="clock" />
                <span>
                  {readOnly
                    ? t("conversation.showEarlierTurns", {
                        count: hiddenTurns,
                        total: navTurns.length,
                      })
                    : t("conversation.showPreviousTurn")}
                </span>
              </button>
            </div>
          )}
          {stream.map((chunk, index) => {
            const flat = chunk.items.flatMap((i) => i.blocks);
            const key =
              chunkKeys.get(chunk) ??
              groupKeys.get(chunk.items[0]) ??
              flat[0].id;
            const anchor = flat.map((b) => anchors.get(b.id)).find(Boolean);
            if (chunk.assistant) {
              return (
                <div
                  className="message-turn-container assistant-turn"
                  key={key}
                  id={anchor}
                  data-history-id={key}
                  data-canonical-messages={canonicalMessages(flat)}
                >
                  <PluginAnswerVariants blocks={flat} readOnly={readOnly}>
                    {chunk.items.map((item) => (
                      <div
                        key={groupKeys.get(item) ?? item.blocks[0].id}
                        className="assistant-piece-anchor"
                        data-interaction-key={
                          item.type === "single"
                            ? blockKey(item.blocks[0])
                            : undefined
                        }
                        data-history-id={
                          groupKeys.get(item) ?? item.blocks[0].id
                        }
                      >
                        {renderPiece(
                          item,
                          undefined,
                          readOnly,
                          toolPresentation(item),
                        )}
                      </div>
                    ))}
                    <ConversationActionBar
                      blocks={flat}
                      historyView={transcript.historyView}
                      readOnly={readOnly}
                      retryOperationId={state.retryOperationId}
                      lifecycle={transcript.turnLifecycle}
                      inboxActive={transcript.inboxActive}
                      hasLaterOutput={(operationId) =>
                        stream.some(
                          (next, nextIndex) =>
                            nextIndex > index &&
                            next.assistant &&
                            next.items.some((item) =>
                              item.blocks.some(
                                (block) => assistantOutputOperation(block) === operationId,
                              ),
                            ),
                        )
                      }
                    />
                  </PluginAnswerVariants>
                </div>
              );
            }
            const item = chunk.items[0],
              b = item.blocks[0];
            return item.type === "single" && b.role === "user" ? (
              <div
                className="message-turn-container user-turn"
                key={key}
                id={anchor}
                data-message-source={
                  isDirectUserSource(b.payload.source) ? "user" : "carrier"
                }
                data-history-id={key}
                data-canonical-messages={canonicalMessages(item.blocks)}
              >
                {userLabel && isDirectUserSource(b.payload.source) && (
                  <span className="muted" data-testid="parent-input-label">
                    {userLabel}
                  </span>
                )}
                <PluginBlockSlots
                  blocks={item.blocks}
                  readOnly={readOnly}
                  placement="before"
                />
                <BlockView block={b} readOnly={readOnly} />
                <PluginBlockSlots blocks={item.blocks} readOnly={readOnly} />
                <ConversationActionBar
                  blocks={item.blocks}
                  user
                  readOnly={readOnly}
                />
              </div>
            ) : (
              <Fragment key={key}>
                {renderPiece(item, anchor, readOnly, toolPresentation(item))}
              </Fragment>
            );
          })}
          {!readOnly && !state.isCreatingSession && transcript.controlModelActivity ? (
            (() => {
              const activity = transcript.controlModelActivity;
              const model = activity.model?.trim() || "";
              const isGenerate = activity.kind === "generate";
              const statusText =
                activity.phase === "thinking"
                  ? model
                    ? t(
                        isGenerate
                          ? "conversation.controlGenerateThinkingModel"
                          : "conversation.controlDecisionThinkingModel",
                        { model },
                      )
                    : t(
                        isGenerate
                          ? "conversation.controlGenerateThinking"
                          : "conversation.controlDecisionThinking",
                      )
                  : activity.phase === "deciding"
                    ? model
                      ? t(
                          isGenerate
                            ? "conversation.controlGenerateDecidingModel"
                            : "conversation.controlDecisionDecidingModel",
                          { model },
                        )
                      : t(
                          isGenerate
                            ? "conversation.controlGenerateDeciding"
                            : "conversation.controlDecisionDeciding",
                        )
                    : model
                      ? t(
                          isGenerate
                            ? "conversation.controlGenerateWaitingModel"
                            : "conversation.controlDecisionWaitingModel",
                          { model },
                        )
                      : t(
                          isGenerate
                            ? "conversation.controlGenerateWaiting"
                            : "conversation.controlDecisionWaiting",
                        );
              return (
                <div
                  className="control-model-live-banner"
                  data-testid="control-model-live"
                  data-phase={activity.phase}
                >
                  <div className="control-model-live-header">
                    <div className="generating-dots" aria-hidden="true">
                      <span />
                      <span />
                      <span />
                    </div>
                    <span
                      className="control-model-live-status"
                      role="status"
                      aria-live="polite"
                      aria-atomic="true"
                    >
                      {statusText}
                    </span>
                  </div>
                  {activity.thinking ? (
                    <details className="control-model-thinking" open>
                      <summary className="control-model-thinking-summary">
                        {t("conversation.controlDecisionThinkingSummary")}
                      </summary>
                      <div
                        className="control-model-thinking-body"
                        aria-live="off"
                      >
                        {activity.thinking}
                      </div>
                    </details>
                  ) : null}
                </div>
              );
            })()
          ) : !readOnly && !state.isCreatingSession && transcript.slashPending ? (
            <div
              className="session-waiting-banner"
              data-testid="slash-waiting-banner"
            >
              <div className="generating-dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </div>
              <span role="status" aria-live="polite" aria-atomic="true">
                {t("conversation.slashRunning")}
              </span>
            </div>
          ) : !readOnly && !state.isCreatingSession &&
            isBusy(transcript) &&
            !visible.some((b) => b.role === "assistant" && b.payload.text) ? (
            <div className="session-waiting-banner">
              <div className="generating-dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </div>
              <span>{t("conversation.generating")}</span>
            </div>
          ) : null}
        </div>
        <div className="conversation-input-outer-wrap">
          <div className="conversation-input-anchor">
            <FloatingScrollButton
              following={stick}
              targetRef={scroll}
              threshold={85}
              className="floating-scroll-bottom"
              onScrollToBottom={toBottom}
              tooltip={t("conversation.scrollLatest")}
            />
            {!readOnly && !footer && (
              <ComposerNotificationDock
                showHostNotice={!transcript.pendingPermission}
              />
            )}
            {footer ??
              (!readOnly && (() => {
                const pendingRequests = transcript.pendingPermission?.requests ?? [];
                const hasPermissions = pendingRequests.length > 0;
                return (
                  <div
                    className={`conversation-composer-host${hasPermissions ? " has-permission-overlay" : ""}`}
                  >
                    {hasPermissions ? (
                      <div
                        key="perm-overlay"
                        className="composer-stack conversation-permission-footer"
                      >
                        <PermissionReviewPanel requests={pendingRequests} />
                      </div>
                    ) : null}
                    <div
                      key="composer-slot"
                      className={hasPermissions ? "composer-underlay" : undefined}
                      inert={hasPermissions || undefined}
                      aria-hidden={hasPermissions || undefined}
                    >
                      <ComposerStack
                        onSubmitIntent={submissionIntent}
                        hostNoticeInDock
                      />
                    </div>
                  </div>
                );
              })())}
          </div>
        </div>
      </section>
      {/* Turn navigator */}
      <TurnNavigator
        turns={navTurns}
        active={active}
        onNavigate={navigate}
        busy={isBusy(transcript)}
        canLoadOlder={canLoadRemote}
        loadingOlder={loadingOlder}
        onLoadOlder={() => void loadOlder()}
      />
    </div>
  );
}
