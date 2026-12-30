import { userTaskInputAllowed } from "../client/session-kind";
import { Icon as PermissionIcon } from "../shell/Icon";
import { ExpandableNotice } from "./ExpandableNotice";
import { QueueDock } from "./composer/QueueDock";
import { ComposerSurface } from "./composer/ComposerSurface";
import {
  ComposerHostNotice,
  composerHostMessage,
} from "./composer/ComposerHostNotice";
import { StatisticsDock } from "./composer/StatisticsDock";
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react";
import { ComposerImages } from "./composer/Images";
import { AgentModeMenu } from "./composer/AgentModeMenu";
import {
  ComposerActionMenu,
  matchingComposerActions,
  type ComposerMenuAction,
} from "./composer/ComposerActionMenu";
import { ComposerMentionMenu } from "./composer/ComposerMentionMenu";
import {
  flattenMentionGroups,
  resolveMentionGroups,
  type MentionItem,
} from "./composer/mention-providers";
import {
  SecretVarDialog,
  type SecretVarDialogEditing,
} from "./composer/SecretVarDialog";
import {
  activeSecretTokenForSelection,
  applyAtomicTokenKeyDown,
  detectAtMention,
  findComposerSecretTokens,
  snapSelectionToSecretToken,
  type ComposerSecretTokenSpan,
} from "../client/composer-secret-tokens";
import {
  getSessionVaultRevision,
  listSecretMentionOptions,
  resolveSecretToken,
  subscribeSessionVault,
} from "../client/session-vault";
import "../styles/composer-controls.css";
import { activeSession, useAppDispatch, useAppSelector } from "../state";
import { parseComposerSlashBatch } from "../state/composer-draft";
import { hostReadiness } from "../state/host-readiness";
import { selectedModel } from "../state/model";
import { agentLabel } from "./shared";
import { t } from "../i18n";
const tr = t;
import {
  GlyphIcon,
  Icon,
  isBusy,
  latestUser,
  lower,
  titleCase,
  useMenuEscape,
  useOutside,
} from "./shared";

const SLASH_QUERY = /^\/([^\s]*)$/;

function resizeInput(element: HTMLTextAreaElement) {
  // Collapsing the focused textarea on every keystroke makes the browser
  // scroll its caret into view inside the sticky transcript. Measure a
  // noninteractive copy instead, and apply only the final changed height.
  const measure = element.cloneNode(false) as HTMLTextAreaElement;
  measure.removeAttribute("aria-label");
  measure.removeAttribute("id");
  measure.setAttribute("aria-hidden", "true");
  measure.tabIndex = -1;
  measure.value = element.value;
  Object.assign(measure.style, {
    position: "fixed",
    visibility: "hidden",
    pointerEvents: "none",
    width: `${element.getBoundingClientRect().width}px`,
    height: "0",
    minHeight: "0",
    maxHeight: "none",
    overflow: "hidden",
  });
  element.parentElement?.append(measure);
  const height = `${measure.scrollHeight}px`;
  measure.remove();
  if (element.style.height !== height) element.style.height = height;
}

export function Composer({
  onSubmitIntent,
  hostNoticeInDock = false,
}: { onSubmitIntent?: () => () => void; hostNoticeInDock?: boolean } = {}) {
  const dispatch = useAppDispatch();
  const { state } = useAppSelector(
    (state) => ({
      state,
      facts: JSON.stringify([
        isBusy(state.transcript),
        state.transcript.interrupting,
        state.transcript.inboxActive,
        state.transcript.model?.id,
        state.transcript.model?.providerId,
        state.transcript.model?.variant,
        state.transcript.sessionStatus,
        latestUser(state.transcript)?.messageId,
      ]),
    }),
    (before, after) =>
      before.facts === after.facts &&
      (
        [
          "composer",
          "composerSlashChips",
          "slashCatalog",
          "composerImages",
          "composerFocusRequest",
          "sessionId",
          "sessions",
          "connection",
          "authSession",
          "hostConnection",
          "draftWorkspace",
          "capabilities",
          "isCreatingSession",
          "compactInflight",
          "sessionRecoveryPending",
          "sessionTransportRecovery",
          "sessionRecoveryUnknown",
          "agentInitRetryRequired",
          "autoCompactionRetryAvailable",
          "inboxPending",
          "historyMutationPending",
          "retryPending",
          "imageIntakePending",
          "modeSelectionPending",
          "modelSelectionPending",
          "historyAvailable",
          "travelFailure",
          "historyTruncated",
          "agents",
          "draftAgent",
          "draftAgentComponent",
          "draftMode",
          "draftModel",
          "userSessionDefaults",
          "projectSessionDefaults",
          "availableModels",
          "policy",
          "resolvedLocale",
        ] as const
      ).every((key) => Object.is(before.state[key], after.state[key])),
  );
  const [expandedSession, setExpandedSession] = useState<string>();
  useEffect(() => setExpandedSession(undefined), [state.sessionId]);
  const [menu, setMenu] = useState<"plus" | "model" | "agent" | null>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const mirrorRef = useRef<HTMLDivElement>(null);
  useSyncExternalStore(
    subscribeSessionVault,
    getSessionVaultRevision,
    getSessionVaultRevision,
  );
  // Updating a controlled textarea during preedit can end the browser's composition.
  const initialDraft = useRef(state.composer);
  const composition = useRef<{
    draft: string;
    sessionId: typeof state.sessionId;
  } | null>(null);
  const [slashCursor, setSlashCursor] = useState({
    draft: state.composer,
    index: 0,
  });
  const [dismissedSlash, setDismissedSlash] = useState<string | null>(null);
  const [mentionMenu, setMentionMenu] = useState<{
    start: number;
    end: number;
    query: string;
  } | null>(null);
  const [mentionCursor, setMentionCursor] = useState({ query: "", index: 0 });
  const [dismissedAt, setDismissedAt] = useState<string | null>(null);
  const [secretDialog, setSecretDialog] = useState<{
    replaceStart: number;
    replaceEnd: number;
    editing?: SecretVarDialogEditing;
  } | null>(null);
  const [selectionRange, setSelectionRange] = useState<{
    start: number;
    end: number;
    focused: boolean;
  }>({ start: 0, end: 0, focused: false });
  const [revealedPillSurrogate, setRevealedPillSurrogate] = useState<string | null>(
    null,
  );
  useMenuEscape(menu, () => setMenu(null));
  useOutside(
    ".composer-plus-wrap, .composer-model-picker-wrap, .composer-agent-picker-wrap, .composer-action-menu, .composer-mention-menu, .composer-agent-mode-menu, .model-variant-picker-dropdown",
    () => {
      setMenu(null);
      setMentionMenu(null);
    },
  );
  const session = activeSession(state);
  const child = !userTaskInputAllowed(session, state.publicState);
  const focusedRequest = useRef(state.composerFocusRequest);
  useEffect(() => {
    const request = state.composerFocusRequest;
    if (request === focusedRequest.current) return;
    focusedRequest.current = request;
    if (!request || request.sessionId !== state.sessionId || child) return;
    const element = input.current;
    if (element && !element.disabled) {
      element.focus();
      element.setSelectionRange(element.value.length, element.value.length);
    }
  }, [state.composerFocusRequest, state.sessionId, child]);
  const connected = state.connection === "ws" && !!state.authSession?.authenticated;
  const recovery = state.sessionId ? state.sessionTransportRecovery : null;
  const ready = connected && !recovery;
  const faulted = !!state.sessionId && state.transcript.sessionStatus === "faulted";
  const host = hostReadiness(state);
  const isHostReady = host.ready;
  const isProjectOffline = !isHostReady;
  const offlineDraft =
    !!state.sessionId &&
    !!host.projectId &&
    ["detached", "suspended", "project_mismatch"].includes(host.status);
  const offlineDraftHint = offlineDraft ? t("composer.hostDraft") : undefined;
  const has = (method: string) =>
    state.capabilities?.methods.includes(method) === true;
  // A requested stop is input-ready at once; the runtime settles behind it.
  const turnActive =
    !state.transcript.interrupting &&
    (isBusy(state.transcript) || state.transcript.inboxActive);
  const busy =
    turnActive ||
    state.isCreatingSession ||
    state.compactInflight ||
    state.sessionRecoveryPending;
  const inboxBlocked =
    child ||
    faulted ||
    !ready ||
    isProjectOffline ||
    !state.sessionId ||
    state.isCreatingSession ||
    state.compactInflight ||
    state.inboxPending ||
    state.historyMutationPending ||
    state.retryPending ||
    state.imageIntakePending ||
    state.modeSelectionPending ||
    state.modelSelectionPending ||
    state.agentInitRetryRequired;
  const unsupported = (feature: string) => {
    // TODO: Wire these controls only when native APIs provide the requested behavior.
    dispatch({
      type: "ShowToast",
      kind: "error",
      text: t("composer.unsupported", { feature }),
    });
  };
  const draft = state.composer;
  const slashIndex = slashCursor.draft === draft ? slashCursor.index : 0;
  const setSlashIndex = (value: number | ((index: number) => number)) => {
    setSlashCursor((current) => {
      const index = current.draft === draft ? current.index : 0;
      return {
        draft,
        index: typeof value === "function" ? value(index) : value,
      };
    });
  };
  const parsedBatch = parseComposerSlashBatch(
    draft,
    state.composerImages.length > 0,
    state.composerSlashChips,
    state.slashCatalog,
  );
  const slashMatch = SLASH_QUERY.exec(draft);
  const slashVisible = !offlineDraft && !!slashMatch && dismissedSlash !== draft;
  useEffect(() => {
    if (slashVisible && menu === "plus") setMenu(null);
  }, [slashVisible, menu]);
  const slashAvailable =
    !!state.sessionId &&
    !child &&
    ready &&
    has("session.slash") &&
    !state.modeSelectionPending &&
    !state.agentInitRetryRequired;
  const compactAvailable =
    !!state.sessionId &&
    !child &&
    ready &&
    !busy &&
    has("session.compact") &&
    !state.modeSelectionPending &&
    !state.agentInitRetryRequired;
  const chooseCompact = () => {
    if (!compactAvailable) return;
    const instruction =
      parsedBatch.kind === "server_compact" ? parsedBatch.instruction : "";
    const value = `/compact ${instruction}`;
    dispatch({ type: "SetComposer", value });
    setDismissedSlash(value);
    input.current?.focus();
  };
  useLayoutEffect(() => {
    const element = input.current;
    if (!element) return;
    const active = composition.current;
    if (!active || active.sessionId !== state.sessionId || active.draft !== draft) {
      composition.current = null;
      if (element.value !== draft) element.value = draft;
    }
    resizeInput(element);
    if (mirrorRef.current) mirrorRef.current.scrollTop = element.scrollTop;
  }, [draft, state.sessionId]);
  const submit = (steer = false) => {
    if (isProjectOffline) {
      dispatch({
        type: "ShowToast",
        kind: "error",
        text: composerHostMessage(host, state.hostConnection?.catalogError),
      });
      return;
    }
    if (
      !ready ||
      child ||
      faulted ||
      state.isCreatingSession ||
      state.historyMutationPending ||
      state.retryPending ||
      state.inboxPending ||
      state.compactInflight ||
      state.modelSelectionPending ||
      state.modeSelectionPending ||
      state.sessionRecoveryPending ||
      state.agentInitRetryRequired ||
      state.sessionRecoveryUnknown ||
      state.imageIntakePending ||
      (!draft.trim() &&
        !state.composerImages.length &&
        state.composerSlashChips.length === 0)
    )
      return;
    const canBusyDirectSlash =
      turnActive &&
      parsedBatch.kind === "agent_batch" &&
      parsedBatch.allowWhileBusy &&
      slashAvailable;
    if (turnActive && !canBusyDirectSlash) {
      if (parsedBatch.kind !== "none") {
        void dispatch({ type: "Submit" });
        return;
      }
      const method = steer ? "turn.steer" : "turn.queue";
      if (!inboxBlocked && has(method)) {
        void dispatch(
          steer
            ? { type: "SteerInput", onAdmitted: onSubmitIntent?.() }
            : { type: "QueueInput" },
        );
      }
      return;
    }
    if (
      canBusyDirectSlash ||
      parsedBatch.kind !== "none" ||
      (has("turn.queue") && (state.sessionId || has("session.create")))
    ) {
      const hasTurnInput =
        parsedBatch.kind === "none" ||
        (parsedBatch.kind === "agent_batch" &&
          (parsedBatch.trailingText.trim().length > 0 ||
            state.composerImages.length > 0));
      void dispatch({
        type: "Submit",
        onAdmitted: hasTurnInput ? onSubmitIntent?.() : undefined,
      });
    }
  };
  const currentModelId = session?.model?.id ?? state.transcript.model?.id;
  const model = selectedModel(state);
  const variants = model?.variants ?? [];
  const variant = model?.variant;
  const undo = latestUser(state.transcript);
  const pickVariant = (value: string | null) => {
    setMenu(null);
    dispatch({ type: "SelectModelVariant", value });
  };
  const historyReadLocked =
    !!state.historyMutationPending || !!state.retryPending;
  const historyLocked = historyReadLocked || !!state.agentInitRetryRequired;
  const agentSlashActions: ComposerMenuAction[] = state.slashCatalog
    .filter((entry) => entry.owner === "agent")
    .map((entry) => {
      const requiresArgs = !!entry.args?.some((arg) => arg.required);
      return {
        id: `agent:${entry.name}`,
        commandName: entry.name,
        section: "command",
        label: `/${entry.name}`,
        description: entry.description || entry.usage,
        icon: "activity",
        hint: entry.usage,
        optionId: `composer-slash-agent-${entry.name}`,
        disabled:
          !slashAvailable ||
          historyLocked ||
          (busy && !entry.allow_while_busy),
        run: () => {
          setMenu(null);
          if (slashMatch) {
            const value = requiresArgs ? `/${entry.name} ` : `/${entry.name}`;
            dispatch({ type: "SetComposer", value });
            setDismissedSlash(value);
          } else if (requiresArgs) {
            const value = draft ? `/${entry.name} \n${draft}` : `/${entry.name} `;
            dispatch({ type: "SetComposer", value });
            setDismissedSlash(value);
          } else {
            dispatch({
              type: "AddSlashChip",
              chip: { command: entry.name, raw_args: "" },
            });
          }
          input.current?.focus();
        },
      };
    });
  const ownerId = state.authSession?.authenticated
    ? state.authSession.principal?.owner
    : undefined;
  const secretOptions = listSecretMentionOptions(ownerId, state.sessionId);
  const composerTokens = findComposerSecretTokens(draft, secretOptions);
  const activeSecretToken: ComposerSecretTokenSpan | null = selectionRange.focused
    ? activeSecretTokenForSelection(
        selectionRange.start,
        selectionRange.end,
        composerTokens,
      )
    : null;
  const activeSecretResolved = activeSecretToken
    ? resolveSecretToken(
        activeSecretToken.surrogate,
        ownerId,
        state.sessionId ?? undefined,
      )
    : null;
  const activePillScope =
    activeSecretToken && activeSecretResolved?.canReveal
      ? `${ownerId ?? ""}\0${state.sessionId ?? ""}\0${activeSecretToken.surrogate}`
      : null;
  if (revealedPillSurrogate !== null && revealedPillSurrogate !== activePillScope) {
    setRevealedPillSurrogate(null);
  }
  const pillRevealed =
    activePillScope !== null && revealedPillSurrogate === activePillScope;
  const pillBarRef = useRef<HTMLDivElement>(null);
  const mentionVisible = !offlineDraft && !child && ready && !!mentionMenu;
  const mentionGroups =
    mentionVisible && mentionMenu
      ? resolveMentionGroups(
          { ownerId, sessionId: state.sessionId },
          mentionMenu.query,
        )
      : [];
  const mentionItems = flattenMentionGroups(mentionGroups);
  const mentionIndex =
    mentionCursor.query === (mentionMenu?.query ?? "")
      ? mentionCursor.index
      : 0;
  const activeMentionItem =
    mentionItems.length > 0
      ? mentionItems[mentionIndex % mentionItems.length]
      : undefined;
  const updateSelection = (element: HTMLTextAreaElement, focused = true) => {
    let start = element.selectionStart ?? 0;
    let end = element.selectionEnd ?? start;
    if (composerTokens.length > 0) {
      const snapped = snapSelectionToSecretToken(start, end, composerTokens);
      if (snapped) {
        start = snapped.start;
        end = snapped.end;
        element.setSelectionRange(start, end);
      }
    }
    setSelectionRange((prev) =>
      prev.start === start && prev.end === end && prev.focused === focused
        ? prev
        : { start, end, focused },
    );
  };
  const syncAtMention = (element: HTMLTextAreaElement) => {
    if (offlineDraft || child || !ready) {
      if (mentionMenu) setMentionMenu(null);
      return;
    }
    const mention = detectAtMention(element.value, element.selectionStart);
    if (!mention) {
      if (mentionMenu) setMentionMenu(null);
      if (dismissedAt !== null) setDismissedAt(null);
      return;
    }
    const key = `${element.value.slice(0, mention.start)}\0${mention.start}`;
    if (dismissedAt === key) return;
    setMenu(null);
    setMentionMenu(mention);
  };
  const replaceComposerRange = (
    start: number,
    end: number,
    inserted: string,
    selectInserted = false,
  ) => {
    const element = input.current;
    const currentText = element?.value ?? draft;
    const next = currentText.slice(0, start) + inserted + currentText.slice(end);
    const nextStart = selectInserted ? start : start + inserted.length;
    const nextEnd = start + inserted.length;
    setMentionMenu(null);
    setDismissedAt(null);
    dispatch({ type: "SetComposer", value: next });
    setSelectionRange({ start: nextStart, end: nextEnd, focused: true });
    requestAnimationFrame(() => {
      if (element?.isConnected) {
        element.focus();
        element.setSelectionRange(nextStart, nextEnd);
      }
    });
  };
  const selectMentionItem = (item: MentionItem) => {
    if (!mentionMenu) return;
    const { start, end } = mentionMenu;
    if (item.action.kind === "open_secret_create") {
      setMentionMenu(null);
      setDismissedAt(null);
      setSecretDialog({ replaceStart: start, replaceEnd: end });
      return;
    }
    replaceComposerRange(start, end, item.action.text);
  };
  const removeActiveSecretToken = (token: ComposerSecretTokenSpan) => {
    const removeEnd =
      draft[token.end] === " " ? token.end + 1 : token.end;
    setRevealedPillSurrogate(null);
    replaceComposerRange(token.start, removeEnd, "");
  };
  const menuActions: ComposerMenuAction[] = [
    {
      id: "add_file",
      section: "add",
      label: t("composer.menu.addFile"),
      description: t("composer.menu.addFileDescription"),
      icon: "attach",
      hint: "@",
      disabled: child || !ready || historyLocked,
      run: () => {
        // TODO: File mention/context resolution requires a native API.
        unsupported(t("composer.menu.addFileUnsupported"));
        setMenu(null);
        input.current?.focus();
      },
    },
    {
      id: "add_secret",
      section: "add",
      label: t("composer.menu.addSecret"),
      description: t("composer.menu.addSecretDescription"),
      icon: "key",
      hint: "@",
      disabled: child || !ready || offlineDraft || historyLocked,
      run: () => {
        const element = input.current;
        const start = element?.selectionStart ?? draft.length;
        const end = element?.selectionEnd ?? start;
        setMenu(null);
        setMentionMenu(null);
        setSecretDialog({ replaceStart: start, replaceEnd: end });
      },
    },
    ...agentSlashActions,
    {
      id: "compact",
      section: "command",
      label: t("composer.menu.compact"),
      description: compactAvailable
        ? t("composer.slash.compact")
        : t("composer.compact.unavailable"),
      icon: "compact",
      hint: "/compact",
      optionId: "composer-slash-compact",
      disabled:
        child ||
        !ready ||
        busy ||
        historyLocked ||
        !state.sessionId ||
        !has("session.compact"),
      run: () => {
        setMenu(null);
        if (slashVisible) chooseCompact();
        else dispatch({ type: "OpenCompact", value: state.sessionId });
      },
    },
    {
      id: "undo",
      section: "command",
      label: t("composer.menu.undo"),
      description: t("composer.menu.undoDescription"),
      icon: "undo",
      hint: "Ctrl+Z",
      disabled:
        child ||
        !ready ||
        busy ||
        historyLocked ||
        !undo ||
        state.historyAvailable?.undo === false ||
        !has("history.travel"),
      run: () => {
        setMenu(null);
        dispatch({ type: "RevertTurn", value: undo?.messageId });
      },
    },
    {
      id: "redo",
      section: "command",
      label: t("composer.menu.redo"),
      description: t("composer.menu.redoDescription"),
      icon: "undo",
      disabled:
        child ||
        !ready ||
        busy ||
        historyLocked ||
        !state.sessionId ||
        state.historyAvailable?.redo === false ||
        !has("history.travel"),
      run: () => {
        setMenu(null);
        dispatch({ type: "HistoryRedo" });
      },
    },
    {
      id: "checkpoint",
      section: "command",
      label: t("composer.menu.checkpoint"),
      description: t("composer.menu.checkpointDescription"),
      icon: "clock",
      disabled:
        child ||
        !ready ||
        busy ||
        historyLocked ||
        !state.sessionId ||
        !has("checkpoint.create"),
      run: () => {
        setMenu(null);
        dispatch({ type: "Checkpoint" });
      },
    },
    ...(state.historyTruncated
      ? [
          {
            id: "earlier",
            section: "command" as const,
            label: t("composer.menu.earlier"),
            description: t("composer.menu.earlierDescription"),
            icon: "clock",
            disabled: !ready || historyReadLocked || !has("session.blocks"),
            run: () => {
              setMenu(null);
              dispatch({ type: "LoadEarlier" });
            },
          },
        ]
      : []),
  ];
  const slashActions = matchingComposerActions(
    menuActions,
    slashMatch?.[1] ?? "",
  );
  const slashAction =
    slashActions[slashIndex % Math.max(1, slashActions.length)];
  const activeSlashId = slashAction
    ? (slashAction.optionId ?? `composer-slash-${slashAction.id}`)
    : undefined;
  const actionMenu =
    menu === "plus" || slashVisible ? (
      <ComposerActionMenu
        actions={
          slashVisible
            ? menuActions.map((action) => ({
                ...action,
                run: () => {
                  if (action.id !== "compact")
                    dispatch({ type: "SetComposer", value: "" });
                  action.run();
                },
              }))
            : menuActions
        }
        mode={slashVisible ? "slash" : "full"}
        query={slashVisible ? slashMatch![1] : ""}
        activeId={slashVisible ? activeSlashId : undefined}
      />
    ) : null;
  const canExpand = !!state.sessionId && !child;
  const expanded = canExpand && expandedSession === state.sessionId;
  const modelLabel = model?.name ?? currentModelId ?? t("composer.pickModel");
  const modelTitle = session?.pendingModelChange
    ? t("composer.model.pending", {
        configured: model?.name ?? currentModelId ?? "",
        active: [
          session.turnModelSelection?.provider_id ??
            session.appliedModelSelection?.provider_id,
          session.turnModelSelection?.model ??
            session.appliedModelSelection?.model,
        ].filter(Boolean).join("/"),
      })
    : session?.outputTokenBudget
      ? [
          modelLabel,
          t("composer.model.outputBudget", {
            configured: session.outputTokenBudget.configured,
            effective: session.outputTokenBudget.effective,
          }),
          session.outputTokenBudget.cap_source
            ? t(`composer.model.outputCap.${session.outputTokenBudget.cap_source}`)
            : undefined,
        ].filter(Boolean).join(" · ")
      : modelLabel;
  return (
    <ComposerSurface
      expanded={expanded}
      menu={
        <>
          {actionMenu}
          {mentionVisible && mentionMenu && (
            <ComposerMentionMenu
              groups={mentionGroups}
              activeItemId={activeMentionItem?.id}
              onHover={(index) =>
                setMentionCursor({ query: mentionMenu.query, index })
              }
              onSelect={selectMentionItem}
            />
          )}
          {secretDialog && (
            <SecretVarDialog
              key={`${secretDialog.editing?.surrogate ?? "new"}:${secretDialog.replaceStart}:${secretDialog.replaceEnd}`}
              ownerId={ownerId}
              sessionId={state.sessionId}
              editing={secretDialog.editing}
              onSave={(tokenText) => {
                const { replaceStart, replaceEnd, editing } = secretDialog;
                setSecretDialog(null);
                setRevealedPillSurrogate(null);
                replaceComposerRange(
                  replaceStart,
                  replaceEnd,
                  tokenText,
                  Boolean(editing),
                );
              }}
              onClose={() => {
                const savedRange = secretDialog;
                setSecretDialog(null);
                requestAnimationFrame(() => {
                  const element = input.current;
                  if (element?.isConnected) {
                    element.focus();
                    element.setSelectionRange(
                      savedRange.replaceEnd,
                      savedRange.replaceEnd,
                    );
                  }
                });
              }}
            />
          )}
          {menu === "agent" && (
            <AgentModeMenu
              agents={state.agents}
              agent={state.draftAgent}
              agentComponent={state.draftAgentComponent}
              mode={state.draftMode}
              pinned={!!state.sessionId}
              pending={
                state.modeSelectionPending ||
                state.modelSelectionPending ||
                state.isCreatingSession ||
                !ready ||
                !isHostReady
              }
              onSelect={(agent, mode) => {
                setMenu(null);
                dispatch({
                  type: "SetAgentMode", agent: agent.name, mode, catalogRow: agent,
                });
                input.current?.focus();
              }}
            />
          )}
          {menu === "model" && (
            <div
              className="model-variant-picker-dropdown"
              onClick={(e) => e.stopPropagation()}
            >
              <button
                className="model-picker-item"
                type="button"
                disabled={
                  child ||
                  !ready ||
                  state.isCreatingSession ||
                  state.modeSelectionPending ||
                  state.modelSelectionPending ||
                  (!!state.sessionId && !has("session.set_model"))
                }
                onClick={() => {
                  setMenu(null);
                  dispatch({ type: "OpenModelSelect" });
                }}
              >
                <div className="model-picker-item-left">
                  <Icon name="model" />
                  <span>{t("composer.pickModelEllipsis")}</span>
                </div>
                <GlyphIcon name="chevron" className="model-picker-chevron" />
              </button>
              <div className="model-picker-divider" />
              <div className="model-picker-section-title">
                {t("composer.model.section")}
              </div>
              {variants.length ? (
                <>
                  {[null, ...variants].map((v) => {
                    const selected =
                      v === null
                        ? !variant || variant === "default"
                        : variant === v;
                    return (
                      <button
                        key={v ?? "default"}
                        className={`model-picker-item${selected ? " active" : ""}`}
                        type="button"
                        disabled={
                          child ||
                          !ready ||
                          state.isCreatingSession ||
                          state.modeSelectionPending ||
                          state.modelSelectionPending ||
                          (!!state.sessionId && !has("session.set_model"))
                        }
                        onClick={() => pickVariant(v)}
                      >
                        <div className="model-picker-item-left">
                          <span>
                            {v === null
                              ? t("composer.defaultVariant")
                              : titleCase(v)}
                          </span>
                        </div>
                        {selected && (
                          <span className="model-picker-check">
                            <GlyphIcon name="check" size={14} />
                          </span>
                        )}
                      </button>
                    );
                  })}
                </>
              ) : (
                <div className="model-picker-item disabled">
                  <span className="model-picker-disabled-hint">
                    {t("composer.noVariants")}
                  </span>
                </div>
              )}
            </div>
          )}
        </>
      }
      clip={isProjectOffline && !hostNoticeInDock}
    >
      {!hostNoticeInDock && <ComposerHostNotice />}
      {recovery && connected && (
        <ExpandableNotice
          className="inline-notice"
          tone="warn"
          marker="none"
          role="status"
          text={t(`session.transport.${recovery}`)}
          action={
            recovery === "failed" && (
              <button
                type="button"
                className="ghost-btn"
                onClick={() => dispatch({ type: "RecoverSessionTransport" })}
              >
                {t("session.transport.retry")}
              </button>
            )
          }
        />
      )}
      {!child && state.sessionId && state.travelFailure && (
        <ExpandableNotice
          className="composer-offline-banner"
          tone="warn"
          role="status"
          data-testid="travel-failure-notice"
          text={t("conversation.travelFailureNotice", {
            turn: state.travelFailure.failed_invocation.turn_id,
            round: state.travelFailure.failed_invocation.round_id,
            tool: state.travelFailure.failed_invocation.tool_name,
            reason: state.travelFailure.failure_message,
          })}
        />
      )}
      {!child &&
        state.sessionId &&
        faulted && (
          <ExpandableNotice
            className="composer-offline-banner"
            role="status"
            text={t("sessionRecovery.faulted")}
            action={
              <button
                type="button"
                className="composer-offline-reconnect-btn"
                disabled={!ready || !isHostReady || busy || session?.archived}
                onClick={() => dispatch({ type: "ReopenFaultedSession" })}
              >
                {t("sessionRecovery.reopen")}
              </button>
            }
          />
        )}
      {!child &&
        state.sessionId &&
        !faulted &&
        (state.agentInitRetryRequired ||
          state.autoCompactionRetryAvailable ||
          state.sessionRecoveryUnknown) && (
          <ExpandableNotice
            className="composer-offline-banner"
            role="status"
            data-testid="session-recovery-notice"
            text={t(
              state.sessionRecoveryUnknown
                ? "sessionRecovery.unknown"
                : state.agentInitRetryRequired
                  ? "sessionRecovery.initNotice"
                  : "sessionRecovery.autoNotice",
            )}
            action={
              state.sessionRecoveryUnknown ? (
                <button
                  type="button"
                  className="composer-offline-reconnect-btn"
                  disabled={
                    !ready || !isHostReady || state.sessionRecoveryPending
                  }
                  onClick={() => dispatch({ type: "CheckSessionRecovery" })}
                >
                  {t("sessionRecovery.checkStatus")}
                </button>
              ) : state.agentInitRetryRequired ? (
                <button
                  type="button"
                  className="composer-offline-reconnect-btn"
                  data-testid="retry-agent-init"
                  disabled={!ready || !isHostReady || busy || session?.archived}
                  onClick={() => dispatch({ type: "RetryAgentInit" })}
                >
                  {t("sessionRecovery.retryInit")}
                </button>
              ) : (
                <button
                  type="button"
                  className="composer-offline-reconnect-btn"
                  data-testid="retry-auto-compaction"
                  disabled={
                    !ready ||
                    !isHostReady ||
                    busy ||
                    session?.archived ||
                    state.transcript.sessionStatus !== "idle"
                  }
                  onClick={() => dispatch({ type: "RetryAutoCompaction" })}
                >
                  {t("sessionRecovery.retryAuto")}
                </button>
              )
            }
          />
        )}
      <ComposerImages
        images={state.composerImages}
        onRemove={(id) => dispatch({ type: "RemoveComposerImage", value: id })}
      />
      {state.composerSlashChips.length > 0 && (
        <div className="composer-slash-chips" data-testid="composer-control-strip">
          {state.composerSlashChips.map((chip, index) => (
            <span
              key={`${chip.command}-${index}`}
              className="composer-slash-chip"
            >
              <span className="composer-slash-chip-name">
                /{chip.command}
                {chip.raw_args ? ` ${chip.raw_args}` : ""}
              </span>
              <button
                type="button"
                className="composer-slash-chip-remove"
                aria-label={t("composer.slash.removeChip", {
                  name: chip.command,
                })}
                onClick={() => dispatch({ type: "RemoveSlashChip", index })}
              >
                <Icon name="close" size={12} />
              </button>
            </span>
          ))}
        </div>
      )}
      {activeSecretToken && (
        <div
          ref={pillBarRef}
          className="composer-secret-pill-bar"
          data-testid="composer-secret-pill-bar"
          role="toolbar"
          aria-label={activeSecretToken.label ?? activeSecretToken.surrogate}
          onMouseDown={(event) => event.preventDefault()}
          onBlur={(event) => {
            const next = event.relatedTarget as Node | null;
            if (
              next &&
              (pillBarRef.current?.contains(next) || input.current === next)
            ) {
              return;
            }
            setSelectionRange((prev) =>
              prev.focused ? { ...prev, focused: false } : prev,
            );
          }}
        >
          <span className="composer-secret-pill-bar-meta">
            <Icon name="key" size={12} aria-hidden="true" />
            <code>{activeSecretToken.label ?? activeSecretToken.surrogate}</code>
            {pillRevealed &&
              activeSecretResolved?.canReveal &&
              activeSecretResolved.rawText !== undefined && (
                <code className="composer-secret-pill-bar-secret">
                  {activeSecretResolved.rawText}
                </code>
              )}
          </span>
          <span className="composer-secret-pill-bar-actions">
            <button
              type="button"
              className="composer-secret-pill-bar-btn"
              aria-label={t(
                pillRevealed
                  ? "vaultSecret.hide"
                  : activeSecretResolved?.canReveal
                    ? "vaultSecret.reveal"
                    : "vaultSecret.unavailable",
              )}
              title={t(
                pillRevealed
                  ? "vaultSecret.hide"
                  : activeSecretResolved?.canReveal
                    ? "vaultSecret.reveal"
                    : "vaultSecret.unavailable",
              )}
              aria-pressed={pillRevealed}
              disabled={!activeSecretResolved?.canReveal}
              onClick={() => {
                if (activePillScope !== null) {
                  setRevealedPillSurrogate((prev) =>
                    prev === activePillScope ? null : activePillScope,
                  );
                }
              }}
            >
              <Icon
                name={pillRevealed ? "eye-off" : "eye"}
                size={13}
              />
            </button>
            <button
              type="button"
              className="composer-secret-pill-bar-btn"
              aria-label={t("composer.secret.pillEdit")}
              title={t("composer.secret.pillEdit")}
              onClick={() => {
                setMentionMenu(null);
                setSecretDialog({
                  replaceStart: activeSecretToken.start,
                  replaceEnd: activeSecretToken.end,
                  editing: {
                    surrogate: activeSecretToken.surrogate,
                    label: activeSecretToken.label,
                    pending: activeSecretToken.pending,
                  },
                });
              }}
            >
              <Icon name="edit" size={13} />
            </button>
            <button
              type="button"
              className="composer-secret-pill-bar-btn"
              aria-label={t("composer.secret.pillRemove")}
              title={t("composer.secret.pillRemove")}
              onClick={() => removeActiveSecretToken(activeSecretToken)}
            >
              <Icon name="close" size={13} />
            </button>
          </span>
        </div>
      )}
      <div
        className={`composer-editor${composerTokens.length > 0 ? " has-secret-pills" : ""}`}
      >
      {composerTokens.length > 0 && (
        <div
          ref={mirrorRef}
          className="composer-secret-mirror"
          aria-hidden="true"
        >
          {(() => {
            const parts: ReactNode[] = [];
            let cursor = 0;
            for (const token of composerTokens) {
              if (token.start > cursor) {
                parts.push(draft.slice(cursor, token.start));
              }
              parts.push(
                <mark
                  key={`${token.start}:${token.surrogate}`}
                  className="composer-secret-pill"
                  data-active={
                    activeSecretToken?.start === token.start || undefined
                  }
                >
                  {token.raw}
                </mark>,
              );
              cursor = token.end;
            }
            const tail = draft.slice(cursor);
            if (tail) parts.push(tail);
            if (draft.endsWith("\n")) parts.push("\n");
            return parts;
          })()}
        </div>
      )}
      {canExpand && (
        <button
          type="button"
          className="composer-expand-btn"
          aria-pressed={expanded}
          aria-label={t(expanded ? "composer.collapse" : "composer.expand")}
          title={t(expanded ? "composer.collapse" : "composer.expand")}
          onClick={() => setExpandedSession(expanded ? undefined : state.sessionId ?? undefined)}
        >
          <Icon name={expanded ? "collapse-corners" : "expand-corners"} size={14} />
        </button>
      )}
      <textarea
        ref={input}
        className="home-composer-textarea"
        aria-label={t("composer.message")}
        placeholder={
          child
            ? tr("composer.childReadOnly")
            : offlineDraftHint ??
              (busy ? t("composer.inbox.busyPlaceholder") : tr("composer.placeholder"))
        }
        defaultValue={initialDraft.current}
        disabled={
          child || !connected || (isProjectOffline && !offlineDraft) ||
          (state.isCreatingSession && !recovery)
        }
        rows={2}
        aria-controls={
          mentionVisible
            ? "composer-mention-palette"
            : slashVisible
              ? "composer-slash-palette"
              : undefined
        }
        aria-expanded={mentionVisible || slashVisible || undefined}
        aria-activedescendant={
          mentionVisible
            ? activeMentionItem?.optionId
            : slashVisible
              ? activeSlashId
              : undefined
        }
        onScroll={(event) => {
          if (mirrorRef.current) {
            mirrorRef.current.scrollTop = event.currentTarget.scrollTop;
          }
        }}
        onFocus={(event) => updateSelection(event.currentTarget, true)}
        onBlur={(event) => {
          const next = event.relatedTarget as Node | null;
          if (next && pillBarRef.current?.contains(next)) return;
          setSelectionRange((prev) =>
            prev.focused ? { ...prev, focused: false } : prev,
          );
        }}
        onSelect={(event) => {
          if (composition.current) return;
          updateSelection(event.currentTarget, true);
        }}
        onPaste={(event) => {
          if (offlineDraft) return; // Keep native text paste, but do not admit attachments.
          const files = Array.from(event.clipboardData.items)
            .filter(
              (item) => item.kind === "file" && item.type.startsWith("image/"),
            )
            .map((item) => item.getAsFile())
            .filter((file): file is File => !!file);
          if (!files.length) return;
          event.preventDefault();
          const pasted = event.clipboardData.getData("text/plain");
          if (pasted) {
            const element = event.currentTarget,
              start = element.selectionStart,
              end = element.selectionEnd;
            const value =
              element.value.slice(0, start) + pasted + element.value.slice(end);
            dispatch({ type: "SetComposer", value });
            requestAnimationFrame(() => {
              if (element.isConnected && element.value === value)
                element.setSelectionRange(
                  start + pasted.length,
                  start + pasted.length,
                );
            });
          }
          dispatch({ type: "PasteComposerImages", files });
        }}
        onCompositionStart={() => {
          composition.current = { draft, sessionId: state.sessionId };
        }}
        onCompositionEnd={(event) => {
          if (!composition.current) return;
          composition.current = null;
          const element = event.currentTarget;
          if (element.value === draft) resizeInput(element);
          else dispatch({ type: "SetComposer", value: element.value });
          syncAtMention(element);
          updateSelection(element, true);
        }}
        onChange={(event) => {
          const element = event.currentTarget;
          if (
            composition.current ||
            (event.nativeEvent as InputEvent).isComposing
          ) {
            resizeInput(element);
            return;
          }
          if (element.value !== draft)
            dispatch({ type: "SetComposer", value: element.value });
          syncAtMention(element);
          updateSelection(element, true);
        }}
        onClick={(event) => {
          updateSelection(event.currentTarget, true);
          syncAtMention(event.currentTarget);
        }}
        onKeyUp={(event) => {
          if (
            composition.current ||
            event.nativeEvent.isComposing ||
            event.nativeEvent.keyCode === 229
          )
            return;
          if (
            ["ArrowLeft", "ArrowRight", "Home", "End", "Backspace", "Delete"].includes(
              event.key,
            )
          ) {
            updateSelection(event.currentTarget, true);
            syncAtMention(event.currentTarget);
          }
        }}
        onKeyDown={(e) => {
          if (
            composition.current ||
            e.nativeEvent.isComposing ||
            e.nativeEvent.keyCode === 229
          )
            return;
          if (mentionVisible && mentionMenu && e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            setDismissedAt(
              `${e.currentTarget.value.slice(0, mentionMenu.start)}\0${mentionMenu.start}`,
            );
            setMentionMenu(null);
            return;
          }
          if (
            mentionVisible &&
            mentionMenu &&
            mentionItems.length > 0 &&
            ["ArrowDown", "ArrowUp", "Tab"].includes(e.key)
          ) {
            e.preventDefault();
            if (e.key === "Tab" && activeMentionItem) {
              selectMentionItem(activeMentionItem);
            } else {
              const delta = e.key === "ArrowDown" ? 1 : -1;
              setMentionCursor({
                query: mentionMenu.query,
                index:
                  (mentionIndex + delta + mentionItems.length) %
                  mentionItems.length,
              });
            }
            return;
          }
          if (
            mentionVisible &&
            mentionMenu &&
            e.key === "Enter" &&
            !e.shiftKey &&
            activeMentionItem
          ) {
            e.preventDefault();
            selectMentionItem(activeMentionItem);
            return;
          }
          if (composerTokens.length > 0 && !e.metaKey && !e.ctrlKey && !e.altKey) {
            const atomic = applyAtomicTokenKeyDown(
              e.currentTarget.value,
              e.currentTarget.selectionStart ?? 0,
              e.currentTarget.selectionEnd ?? 0,
              e.key,
              e.shiftKey,
              composerTokens,
            );
            if (atomic.handled) {
              e.preventDefault();
              const element = e.currentTarget;
              if (atomic.nextText !== undefined) {
                dispatch({ type: "SetComposer", value: atomic.nextText });
              }
              setSelectionRange({
                start: atomic.nextStart,
                end: atomic.nextEnd,
                focused: true,
              });
              requestAnimationFrame(() => {
                if (element.isConnected) {
                  element.setSelectionRange(atomic.nextStart, atomic.nextEnd);
                }
              });
              return;
            }
          }
          if (slashVisible && e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            setDismissedSlash(draft);
            return;
          }
          if (slashVisible && ["ArrowUp", "ArrowDown", "Tab"].includes(e.key)) {
            e.preventDefault();
            if (!slashAction) return;
            if (e.key === "Tab") {
              if (slashAction.disabled) return;
              if (slashAction.id === "compact") chooseCompact();
              else
                dispatch({
                  type: "SetComposer",
                  value: `/${slashAction.commandName ?? slashAction.id}`,
                });
            } else {
              setSlashIndex(
                (index) =>
                  (index +
                    (e.key === "ArrowDown" ? 1 : -1) +
                    slashActions.length) %
                  slashActions.length,
              );
            }
            return;
          }
          if (slashVisible && e.key === "Enter" && !e.shiftKey && slashAction) {
            const actionName = (
              slashAction.commandName ?? slashAction.id
            ).toLowerCase();
            const typedLower = slashMatch![1].toLowerCase();
            const isBuiltinUiCommand =
              !slashAction.commandName && slashAction.id !== "compact";
            if (isBuiltinUiCommand) {
              e.preventDefault();
              if (slashAction.disabled) return;
              dispatch({ type: "SetComposer", value: "" });
              slashAction.run();
              return;
            }
            if (actionName !== typedLower) {
              e.preventDefault();
              if (slashAction.disabled) return;
              if (slashAction.id === "compact") chooseCompact();
              else slashAction.run();
              return;
            }
          }
          if (!child && e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            submit();
          }
        }}
      />
      </div>
      <div className="composer-bottom-bar home-composer-bottom-bar">
        <div className="composer-left-actions composer-bar-left">
          <div className="composer-plus-wrap">
            <button
              className={`composer-plus-btn${menu === "plus" ? " active" : ""}`}
              title={t("composer.menu.actions")}
              aria-label={t("composer.menu.actions")}
              type="button"
              aria-haspopup="listbox"
              aria-expanded={menu === "plus"}
              aria-controls={
                menu === "plus" ? "composer-slash-palette" : undefined
              }
              disabled={child || !ready}
              onClick={(e) => {
                e.stopPropagation();
                if (menu === "plus") setMenu(null);
                else {
                  if (slashVisible) setDismissedSlash(draft);
                  setMenu("plus");
                }
              }}
            >
              <Icon
                name="plus"
                size={15}
                strokeWidth="2.2"
                aria-hidden="true"
              />
            </button>
          </div>
          <button
            type="button"
            className="composer-permission-btn"
            data-testid="composer-session-permissions"
            aria-label={t("sessionPermissions.title")}
            title={t(
              !state.sessionId
                ? "sessionPermissions.needSession"
                : child || session?.archived
                  ? "sessionPermissions.readOnly"
                  : "sessionPermissions.title",
            )}
            disabled={
              !state.sessionId ||
              child ||
              !!session?.archived ||
              !ready ||
              !has("permission.get")
            }
            onClick={() => {
              setMenu(null);
              dispatch({ type: "OpenSessionPermissionsDialog" });
            }}
          >
            <PermissionIcon name="shield" size={15} aria-hidden="true" />
            {state.policy?.config.review && (
              <span
                aria-label={t("sessionPermissions.reviewOn")}
                title={t("sessionPermissions.reviewOn")}
              >
                ·
              </span>
            )}
          </button>
        </div>
        <div className="composer-right-actions composer-bar-right">
          <div className="composer-agent-picker-wrap">
            <button
              className={`composer-pill composer-agent-pill${menu === "agent" ? " active" : ""}`}
              data-testid="composer-agent-pill"
              title={
                !isHostReady
                  ? t("composer.agent.disabledHost")
                  : state.sessionId
                    ? t("composer.mode.pinned")
                    : t("composer.mode.menu")
              }
              type="button"
              aria-haspopup="menu"
              aria-expanded={menu === "agent"}
              aria-busy={state.modeSelectionPending || undefined}
              disabled={
                child ||
                faulted ||
                !ready ||
                state.isCreatingSession ||
                (!!state.sessionId && !has("session.set_mode")) ||
                state.modeSelectionPending ||
                state.modelSelectionPending ||
                state.agentInitRetryRequired ||
                !isHostReady
              }
              onClick={(event) => {
                event.stopPropagation();
                setMenu(menu === "agent" ? null : "agent");
              }}
            >
              <span className="model-pill-name">
                {state.draftAgent ? agentLabel(state.draftAgent) : t("composer.agent.pick")}
                {state.draftMode ? ` · ${state.draftMode}` : ""}
              </span>
              <GlyphIcon
                name="chevron"
                dir="down"
                className="agent-pill-chevron"
              />
            </button>
          </div>
          <div className="composer-model-picker-wrap">
            <button
              className={`composer-pill composer-model-pill${menu === "model" ? " active" : ""}`}
              data-testid="composer-model-pill"
              title={modelTitle}
              type="button"
              aria-haspopup="menu"
              aria-expanded={menu === "model"}
              aria-busy={state.modelSelectionPending || undefined}
              disabled={
                child ||
                !ready ||
                state.isCreatingSession ||
                state.modeSelectionPending ||
                state.modelSelectionPending ||
                state.agentInitRetryRequired ||
                (!!state.sessionId && !has("session.set_model"))
              }
              onClick={(e) => {
                e.stopPropagation();
                setMenu(menu === "model" ? null : "model");
              }}
            >
              <span className="model-pill-icon" aria-hidden="true">
                <Icon name="model" size={14} />
              </span>
              <span
                className="model-pill-name"
              >
                {model?.name ?? currentModelId ?? t("composer.pickModel")}
              </span>
              {variant && lower(variant) !== "default" && (
                <span className="model-pill-variant-tag">
                  · {titleCase(variant)}
                </span>
              )}
              <GlyphIcon
                name="chevron"
                dir="down"
                className="model-pill-chevron"
              />
            </button>
          </div>
          {busy ? (
            <div className="composer-busy-actions">
              <button
                className="composer-stop-square-btn"
                data-testid="composer-stop"
                title={t("composer.interruptPending")}
                aria-label={t("composer.interruptPending")}
                disabled={
                  child ||
                  !ready ||
                  !state.sessionId ||
                  !turnActive ||
                  !has("session.interrupt")
                }
                type="button"
                onClick={() => dispatch({ type: "Interrupt" })}
              >
                <Icon name="stop" size={12} />
              </button>
              {parsedBatch.kind === "agent_batch" &&
                parsedBatch.allowWhileBusy &&
                slashAvailable && (
                  <button
                    className="composer-send-arrow-btn"
                    data-testid="busy-slash-send"
                    title={t("composer.send")}
                    aria-label={t("composer.send")}
                    disabled={
                      child ||
                      !ready ||
                      faulted ||
                      state.isCreatingSession ||
                      state.historyMutationPending ||
                      state.retryPending ||
                      state.inboxPending ||
                      state.compactInflight ||
                      state.modelSelectionPending ||
                      state.modeSelectionPending ||
                      state.sessionRecoveryPending ||
                      state.agentInitRetryRequired ||
                      state.sessionRecoveryUnknown ||
                      state.imageIntakePending
                    }
                    type="button"
                    onClick={() => submit()}
                  >
                    <Icon name="send" size={16} aria-hidden="true" />
                  </button>
                )}
              {(draft.trim() || state.composerImages.length > 0) &&
                parsedBatch.kind === "none" &&
                turnActive && (
                  <>
                    <button
                      className="composer-insert-btn"
                      data-testid="steer-input"
                      title={t("composer.inbox.steerAction")}
                      aria-label={t("composer.inbox.steerAction")}
                      disabled={
                        inboxBlocked || !has("turn.steer") || !!slashMatch
                      }
                      type="button"
                      onClick={() => submit(true)}
                    >
                      <svg
                        width="16"
                        height="16"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                        aria-hidden="true"
                        data-testid="composer-insert-icon"
                      >
                        <path d="M4 5h7a4 4 0 0 1 4 4v10" />
                        <path d="m10 14 5 5 5-5" />
                      </svg>
                      <span>{t("composer.inbox.insertLabel")}</span>
                    </button>
                    <button
                      className="composer-send-arrow-btn queue-btn"
                      data-testid="queue-input"
                      title={t("composer.inbox.queueAction")}
                      aria-label={t("composer.inbox.queueAction")}
                      disabled={
                        inboxBlocked || !has("turn.queue") || !!slashMatch
                      }
                      type="button"
                      onClick={() => submit()}
                    >
                      <Icon name="send" size={16} aria-hidden="true" />
                    </button>
                  </>
                )}
            </div>
          ) : (
            <button
              className="composer-send-arrow-btn"
              title={offlineDraftHint ?? t("composer.send")}
              aria-label={t("composer.send")}
              type="button"
              disabled={
                child ||
                faulted ||
                !ready ||
                isProjectOffline ||
                (!draft.trim() &&
                  !state.composerImages.length &&
                  state.composerSlashChips.length === 0) ||
                (parsedBatch.kind === "none" && !has("turn.queue")) ||
                (parsedBatch.kind === "server_compact" && !compactAvailable) ||
                (parsedBatch.kind === "agent_batch" && !slashAvailable) ||
                state.sessionRecoveryPending ||
                state.agentInitRetryRequired ||
                state.sessionRecoveryUnknown ||
                state.imageIntakePending ||
                state.historyMutationPending ||
                state.retryPending ||
                state.inboxPending ||
                state.modeSelectionPending ||
                state.modelSelectionPending ||
                (!state.sessionId && !has("session.create"))
              }
              onClick={() => submit()}
            >
              <Icon name="send" size={16} />
            </button>
          )}
        </div>
      </div>
    </ComposerSurface>
  );
}
export function TodoPanel() {
  const { todos } = useAppSelector(
    (state) => ({
      todos: state.transcript.todos,
      stamp: JSON.stringify(state.transcript.todos),
      locale: state.resolvedLocale,
    }),
    (before, after) =>
      before.stamp === after.stamp && before.locale === after.locale,
  );
  const [collapsed, setCollapsed] = useState(true);
  if (!todos.length) return null;

  const isCompleted = (s: string) =>
    ["completed", "complete", "done"].includes(lower(s).trim());
  const isRunning = (s: string) =>
    ["in_progress", "in-progress", "running"].includes(lower(s).trim());

  const total = todos.length;
  const runningCount = todos.filter((t: any) => isRunning(t.status)).length;
  const completedCount = todos.filter((t: any) => isCompleted(t.status)).length;
  const cancelledCount = todos.filter(
    (t: any) => t.status === "cancelled",
  ).length;
  const pendingCount = Math.max(
    0,
    total - runningCount - completedCount - cancelledCount,
  );

  return (
    <div className="todo-panel-card">
      <button
        type="button"
        className="todo-panel-header"
        onClick={(e) => {
          e.stopPropagation();
          setCollapsed(!collapsed);
        }}
      >
        <div className="todo-panel-header-left">
          <Icon name="todo" className="todo-header-icon" />
          <span className="todo-panel-title">{tr("todo.title")}</span>
          <span className="todo-panel-divider">·</span>
          <span className="todo-panel-summary">
            {completedCount === total && total > 0
              ? tr("todo.allDone", { total })
              : [
                  runningCount > 0
                    ? tr("todo.running", { count: runningCount })
                    : "",
                  tr("todo.summary", {
                    pending: pendingCount,
                    done: completedCount,
                    total,
                  }),
                  cancelledCount
                    ? tr("todo.cancelled", { count: cancelledCount })
                    : "",
                ]
                  .filter(Boolean)
                  .join(" · ")}
          </span>
        </div>
        <div className="todo-panel-header-right">
          <Icon
            name="down"
            className={`todo-chevron${collapsed ? "" : " expanded"}`}
          />
        </div>
      </button>
      {!collapsed && (
        <div className="todo-panel-body">
          <div className="todo-panel-list">
            {todos.map((todo: any, i: number) => {
              const t = todo;
              const completed = isCompleted(t.status);
              const running = isRunning(t.status);
              return (
                <div
                  key={t.id ?? i}
                  className={`todo-item-row${completed ? " completed" : ""}`}
                >
                  <div className="todo-status-icon-wrap">
                    {completed ? (
                      <svg
                        className="todo-status-check"
                        viewBox="0 0 16 16"
                        width="13"
                        height="13"
                        fill="none"
                        xmlns="http://www.w3.org/2000/svg"
                      >
                        <path
                          d="M3.5 8.5L6.5 11.5L12.5 4.5"
                          stroke="currentColor"
                          strokeWidth="2"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        />
                      </svg>
                    ) : running ? (
                      <span className="todo-pulse-dot" />
                    ) : (
                      <span className="todo-pending-dot" />
                    )}
                  </div>
                  <span
                    className={`todo-content ${
                      completed
                        ? "completed"
                        : running
                          ? "in-progress"
                          : "pending"
                    }`}
                  >
                    {t.status === "cancelled"
                      ? tr("todo.cancelledItem", { content: t.content })
                      : t.content}
                  </span>
                  {t.priority && (
                    <span
                      className={`todo-priority-badge ${lower(t.priority)}`}
                    >
                      {t.priority}
                    </span>
                  )}
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
export function ComposerDock() {
  return <StatisticsDock />;
}
export function ComposerStack({
  onSubmitIntent,
  hostNoticeInDock,
}: { onSubmitIntent?: () => () => void; hostNoticeInDock?: boolean } = {}) {
  return (
    <div className="composer-stack">
      <QueueDock />
      <TodoPanel />
      <Composer
        onSubmitIntent={onSubmitIntent}
        hostNoticeInDock={hostNoticeInDock}
      />
      <ComposerDock />
    </div>
  );
}
