import type { AppState } from "./types";

export type GlobalShortcutAction =
  | { kind: "open_search" }
  | { kind: "new_chat" }
  | { kind: "toggle_rail" }
  | { kind: "focus_composer" };

export interface ShortcutKeyEvent {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  defaultPrevented: boolean;
  isComposing?: boolean;
  keyCode?: number;
  target: EventTarget | null;
}

export interface ShortcutContext {
  authenticated: boolean;
  authRequired: boolean;
  pendingSessionCreation: boolean;
  popupOpen: boolean;
  pluginWorkspaceOpen: boolean;
  modalDomOpen: boolean;
  page: AppState["page"];
}

/** Returns true when keyboard input targets an editable field or CodeMirror editor. */
export function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as {
    tagName?: unknown;
    isContentEditable?: unknown;
    closest?: (selector: string) => unknown;
  };
  const tag = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  if (el.isContentEditable === true) return true;
  if (
    typeof el.closest === "function" &&
    el.closest('[contenteditable="true"], [contenteditable=""], .cm-editor')
  ) {
    return true;
  }
  return false;
}

/** Matches guarded global workspace shortcuts without colliding with IME, inputs, or modals. */
export function matchGlobalShortcut(
  event: ShortcutKeyEvent,
  ctx: ShortcutContext,
): GlobalShortcutAction | null {
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229) {
    return null;
  }
  if (!ctx.authenticated || ctx.authRequired || ctx.pendingSessionCreation) {
    return null;
  }
  if (ctx.popupOpen || ctx.pluginWorkspaceOpen || ctx.modalDomOpen) {
    return null;
  }
  const mod = event.ctrlKey || event.metaKey;
  const lower = event.key.toLowerCase();
  const editable = isEditableTarget(event.target);

  if (mod && !event.altKey && !event.shiftKey && lower === "k") {
    return { kind: "open_search" };
  }
  if (mod && !event.altKey && event.shiftKey && lower === "o") {
    return { kind: "new_chat" };
  }
  if (mod && !event.altKey && !event.shiftKey && lower === "b" && !editable) {
    return { kind: "toggle_rail" };
  }
  if (
    !mod &&
    !event.altKey &&
    event.key === "/" &&
    !editable &&
    (ctx.page === "home" || ctx.page === "conversation")
  ) {
    return { kind: "focus_composer" };
  }
  return null;
}
