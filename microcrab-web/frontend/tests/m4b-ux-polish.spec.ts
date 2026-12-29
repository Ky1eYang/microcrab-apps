import { test, expect } from "@playwright/test";
import { initialState } from "../src/state/model";
import { AppStore } from "../src/state/store";
import {
  sameQueueDockSlice,
  sameSessionRailTranscript,
  sameSessionRowTranscript,
  sameStatisticsDockSlice,
  selectHeaderSubagentKey,
  selectQueueDockSlice,
  selectSessionRailTranscript,
  selectSessionRowTranscript,
  selectStatisticsDockSlice,
} from "../src/state/selectors";
import { matchGlobalShortcut, type ShortcutContext } from "../src/client/shortcuts";
import type { Block, PermissionRequestView } from "../src/client/types";

test("streaming text deltas cause zero invalidations on narrow rail/dock/header selectors", () => {
  const base = {
    ...initialState(),
    page: "conversation" as const,
    sessionId: "sess-1",
    connection: "ws" as const,
    authSession: { authenticated: true },
    sessions: [
      {
        id: "sess-1",
        projectID: null,
        title: "Streaming test",
        archived: false,
        status: "busy" as const,
      },
    ],
    composer: "draft text",
  };
  const noopSubagent = (_b: Block) => false;
  const noopChildId = (_b: Block) => "";

  let rowPrev = selectSessionRowTranscript(base, "sess-1");
  let railPrev = selectSessionRailTranscript(base);
  let headerSubPrev = selectHeaderSubagentKey(base.transcript.blocks, noopSubagent, noopChildId);
  let statsPrev = selectStatisticsDockSlice(base, false);
  let queuePrev = selectQueueDockSlice(base);

  let naiveCount = 0;
  let rowCount = 0;
  let railCount = 0;
  let headerSubCount = 0;
  let statsCount = 0;
  let queueCount = 0;
  let prevTranscript = base.transcript;

  for (let i = 1; i <= 100; i++) {
    const nextState = {
      ...base,
      composer: `draft text ${i}`, // non-empty -> non-empty must not invalidate QueueDock
      transcript: {
        ...base.transcript,
        blocks: [
          {
            id: "b-1",
            kind: "text" as const,
            role: "assistant" as const,
            stream: "streaming" as const,
            payload: { text: "token ".repeat(i) },
          } as Block,
        ],
      },
    };
    if (!Object.is(prevTranscript, nextState.transcript)) naiveCount++;
    prevTranscript = nextState.transcript;

    const rowNext = selectSessionRowTranscript(nextState, "sess-1");
    if (!sameSessionRowTranscript(rowPrev, rowNext)) {
      rowCount++;
      rowPrev = rowNext;
    }
    const railNext = selectSessionRailTranscript(nextState);
    if (!sameSessionRailTranscript(railPrev, railNext)) {
      railCount++;
      railPrev = railNext;
    }
    const headerSubNext = selectHeaderSubagentKey(
      nextState.transcript.blocks,
      noopSubagent,
      noopChildId,
    );
    if (headerSubPrev !== headerSubNext) {
      headerSubCount++;
      headerSubPrev = headerSubNext;
    }
    const statsNext = selectStatisticsDockSlice(nextState, false);
    if (!sameStatisticsDockSlice(statsPrev, statsNext)) {
      statsCount++;
      statsPrev = statsNext;
    }
    const queueNext = selectQueueDockSlice(nextState);
    if (!sameQueueDockSlice(queuePrev, queueNext)) {
      queueCount++;
      queuePrev = queueNext;
    }
  }

  expect(naiveCount).toBe(100);
  expect(rowCount).toBe(0);
  expect(railCount).toBe(0);
  expect(headerSubCount).toBe(0);
  expect(statsCount).toBe(0);
  expect(queueCount).toBe(0);

  // Confirm awaiting-interaction transitions still propagate immediately.
  const withPerm = {
    ...base,
    transcript: {
      ...base.transcript,
      pendingPermission: {
        requests: [{ request_id: "req-1" } as PermissionRequestView],
        proposals: [],
      },
    },
  };
  expect(sameSessionRowTranscript(rowPrev, selectSessionRowTranscript(withPerm, "sess-1"))).toBe(false);
  expect(sameSessionRailTranscript(railPrev, selectSessionRailTranscript(withPerm))).toBe(false);

  // Confirm inactive session rows never invalidate when the active session updates.
  expect(selectSessionRowTranscript(withPerm, "sess-other").awaitingInteraction).toBe(false);

  // Confirm QueueDock reacts when composer empties (draftOccupied true -> false).
  const clearedComposer = { ...base, composer: "" };
  expect(sameQueueDockSlice(queuePrev, selectQueueDockSlice(clearedComposer))).toBe(false);
});

test("matchGlobalShortcut enforces IME, focus, modal, auth, and creation guards", () => {
  const baseCtx: ShortcutContext = {
    authenticated: true,
    authRequired: false,
    pendingSessionCreation: false,
    popupOpen: false,
    pluginWorkspaceOpen: false,
    modalDomOpen: false,
    page: "conversation",
  };
  const key = (overrides: Partial<Parameters<typeof matchGlobalShortcut>[0]>) => ({
    key: "",
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    shiftKey: false,
    defaultPrevented: false,
    isComposing: false,
    keyCode: 0,
    target: { tagName: "DIV" } as unknown as EventTarget,
    ...overrides,
  });
  const textarea = { tagName: "TEXTAREA" } as unknown as EventTarget;
  const cmEditor = {
    tagName: "DIV",
    closest: (sel: string) => (sel.includes(".cm-editor") ? {} : null),
  } as unknown as EventTarget;

  // Happy paths
  expect(matchGlobalShortcut(key({ key: "k", ctrlKey: true }), baseCtx)).toEqual({ kind: "open_search" });
  expect(matchGlobalShortcut(key({ key: "K", metaKey: true }), baseCtx)).toEqual({ kind: "open_search" });
  expect(matchGlobalShortcut(key({ key: "O", ctrlKey: true, shiftKey: true }), baseCtx)).toEqual({ kind: "new_chat" });
  expect(matchGlobalShortcut(key({ key: "b", ctrlKey: true }), baseCtx)).toEqual({ kind: "toggle_rail" });
  expect(matchGlobalShortcut(key({ key: "/" }), baseCtx)).toEqual({ kind: "focus_composer" });

  // Editable target guards: Mod+K stays available, / and Mod+B stay blocked
  expect(matchGlobalShortcut(key({ key: "k", ctrlKey: true, target: textarea }), baseCtx)).toEqual({ kind: "open_search" });
  expect(matchGlobalShortcut(key({ key: "/", target: textarea }), baseCtx)).toBeNull();
  expect(matchGlobalShortcut(key({ key: "b", ctrlKey: true, target: textarea }), baseCtx)).toBeNull();
  expect(matchGlobalShortcut(key({ key: "/", target: cmEditor }), baseCtx)).toBeNull();
  expect(matchGlobalShortcut(key({ key: "b", metaKey: true, target: cmEditor }), baseCtx)).toBeNull();

  // IME / defaultPrevented guards
  expect(matchGlobalShortcut(key({ key: "k", ctrlKey: true, isComposing: true }), baseCtx)).toBeNull();
  expect(matchGlobalShortcut(key({ key: "k", ctrlKey: true, keyCode: 229 }), baseCtx)).toBeNull();
  expect(matchGlobalShortcut(key({ key: "/", defaultPrevented: true }), baseCtx)).toBeNull();

  // Modal / popup / plugin workspace / auth / pending creation guards
  for (const blocked of [
    { authenticated: false },
    { authRequired: true },
    { pendingSessionCreation: true },
    { popupOpen: true },
    { pluginWorkspaceOpen: true },
    { modalDomOpen: true },
  ]) {
    expect(matchGlobalShortcut(key({ key: "k", ctrlKey: true }), { ...baseCtx, ...blocked })).toBeNull();
    expect(matchGlobalShortcut(key({ key: "O", ctrlKey: true, shiftKey: true }), { ...baseCtx, ...blocked })).toBeNull();
  }

  // Bare slash only focuses composer on home/conversation pages
  expect(matchGlobalShortcut(key({ key: "/" }), { ...baseCtx, page: "dashboard" })).toBeNull();
  expect(matchGlobalShortcut(key({ key: "/" }), { ...baseCtx, page: "plugins" })).toBeNull();
});

test("controlled text input actions update store synchronously before any microtask (IME safety)", () => {
  const prevWindow = (globalThis as Record<string, unknown>).window;
  const prevLocation = (globalThis as Record<string, unknown>).location;
  const prevLocalStorage = (globalThis as Record<string, unknown>).localStorage;
  const prevDocument = (globalThis as Record<string, unknown>).document;
  (globalThis as Record<string, unknown>).localStorage = {
    getItem: () => null,
    setItem: () => {},
    removeItem: () => {},
  };
  (globalThis as Record<string, unknown>).location = {
    origin: "http://127.0.0.1:4096",
    protocol: "http:",
    host: "127.0.0.1:4096",
    pathname: "/",
    search: "",
    hash: "",
  };
  (globalThis as Record<string, unknown>).window = {
    location: (globalThis as Record<string, unknown>).location,
    matchMedia: () => ({ matches: false, addEventListener: () => {}, removeEventListener: () => {} }),
  };
  (globalThis as Record<string, unknown>).document = {
    documentElement: { dataset: {}, lang: "", setAttribute: () => {}, getAttribute: () => null },
  };
  try {
    const store = new AppStore();

    store.update({ popup: { type: "rename", sessionId: "s-1", title: "old" } });
    void store.dispatch({ type: "SetPopupTitle", value: "随便" });
    expect(store.getSnapshot().popup).toEqual({ type: "rename", sessionId: "s-1", title: "随便" });

    store.update({ popup: { type: "renameProject", projectId: "p-1", title: "old" } });
    void store.dispatch({ type: "SetPopupTitle", value: "项目" });
    expect(store.getSnapshot().popup).toEqual({ type: "renameProject", projectId: "p-1", title: "项目" });

    store.update({ popup: { type: "compact", sessionId: "s-1", title: "", instruction: "" } });
    void store.dispatch({ type: "SetCompactInstruction", value: "保留结论" });
    expect(store.getSnapshot().popup).toEqual({ type: "compact", sessionId: "s-1", title: "", instruction: "保留结论" });

    store.update({ popup: { type: "modelSelect", query: "" } });
    void store.dispatch({ type: "SetModelSearchQuery", value: "grok" });
    expect(store.getSnapshot().popup).toEqual({ type: "modelSelect", query: "grok" });

    void store.dispatch({ type: "SetFilter", value: "测试" });
    expect(store.getSnapshot().filter).toBe("测试");

    void store.dispatch({ type: "SetComposer", value: "你好" });
    expect(store.getSnapshot().composer).toBe("你好");
  } finally {
    (globalThis as Record<string, unknown>).window = prevWindow;
    (globalThis as Record<string, unknown>).location = prevLocation;
    (globalThis as Record<string, unknown>).localStorage = prevLocalStorage;
    (globalThis as Record<string, unknown>).document = prevDocument;
  }
});
