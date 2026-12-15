import { isDirectUserSource } from "../client/input-source";
import { useEffect, useRef, type SVGProps } from "react";
import type { Block, Transcript } from "../client/types";
import { commonIconShape, IconSvg } from "../ui/icon";

export type FeatureBlock = Block;
export const lower = (value: unknown) => String(value ?? "").toLowerCase();
export const titleCase = (value: string) =>
  value.length <= 3
    ? value.toUpperCase()
    : value.charAt(0).toUpperCase() + value.slice(1);
export const agentLabel = (name: string) =>
  name === "browser-use" ? "Browser Use" : name;
export const formatNumber = (n: number) =>
  Math.round(n).toLocaleString("en-US");
export const elapsed = (b: FeatureBlock) => {
  const start = b.startedMs ?? b.tool?.startedMs,
    end = b.endedMs ?? b.tool?.endedMs;
  return start != null && end != null ? Math.max(0, end - start) : null;
};
export const isCompactInstruction = (b: FeatureBlock) =>
  b.isCompact && lower(b.role) === "user" && lower(b.kind) === "text";
export const isCompactResult = (b: FeatureBlock) =>
  b.isCompact && lower(b.role) === "assistant" && lower(b.kind) === "text";
export const isSubagent = (b: FeatureBlock) =>
  lower(b.kind) === "child" || !!b.tool?.childSessionId;
export const isBusy = (t: Transcript) =>
  !t.interrupting &&
  (lower(t.sessionStatus) === "busy" ||
    (t.blocks ?? []).some(
      (b: FeatureBlock) => lower(b.stream) === "streaming",
    ));
export const isReverted = (t: Transcript, id: string) =>
  (t.revertedForward ?? []).includes(id) ||
  !!(t.revertBoundaryMessageId && id >= t.revertBoundaryMessageId);
export function latestUser(t: Transcript): FeatureBlock | undefined {
  return [...(t.blocks ?? [])]
    .reverse()
    .find(
      (b) =>
        lower(b.role) === "user" &&
        !b.temporary &&
        isDirectUserSource(b.payload.source) &&
        !b.messageId.startsWith("local_") &&
        !isReverted(t, b.messageId),
    );
}
export function childId(b: FeatureBlock) {
  if (b.tool?.childSessionId) return b.tool.childSessionId;
  return "";
}
// The last button or link the user pressed (mouse, touch or keyboard: all
// fire click). A menu opened by that press treats it as its trigger.
let lastPressed: HTMLElement | null = null;
let tracking = false;
function trackPresses() {
  if (tracking) return;
  tracking = true;
  document.addEventListener(
    "click",
    (event) => {
      const target =
        event.target instanceof Element
          ? event.target.closest<HTMLElement>("button, [role=button], a[href]")
          : null;
      if (target) lastPressed = target;
    },
    true,
  );
}

/** Esc closes an open menu and returns focus to the control that opened it.
    `open` is any truthy key for the open menu (a new key is a new menu). The
    handler runs in the window capture phase and stops the event, so Esc
    closes only the menu and not a drawer or dialog behind it. */
export function useMenuEscape(open: unknown, close: () => void) {
  const callback = useRef(close);
  callback.current = close;
  useEffect(trackPresses, []);
  useEffect(() => {
    if (!open) return;
    const trigger =
      lastPressed ??
      (document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null);
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.preventDefault();
      event.stopPropagation();
      callback.current();
      if (trigger?.isConnected) trigger.focus();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [open]);
}

export function useOutside(selector: string, close: () => void) {
  const callback = useRef(close);
  callback.current = close;
  useEffect(() => {
    const handler = (event: PointerEvent) => {
      if (!(event.target instanceof Element) || !event.target.closest(selector))
        callback.current();
    };
    document.addEventListener("pointerdown", handler);
    return () => document.removeEventListener("pointerdown", handler);
  }, [selector]);
}

/** A decorative icon that replaces a text glyph (⌵ ⌃ ⌄ ↗ ✓): hidden from
    assistive tech, so the control's accessible name is its text alone. The
    chevron points right; `dir` turns it down or up. */
export function GlyphIcon({
  name,
  dir,
  size = 12,
  className,
}: {
  name: "chevron" | "check" | "external";
  dir?: "down" | "up";
  size?: number;
  className?: string;
}) {
  return (
    <Icon
      name={name}
      size={size}
      aria-hidden="true"
      focusable="false"
      className={className ? `glyph-icon ${className}` : "glyph-icon"}
      data-dir={dir}
    />
  );
}

export function Icon({
  name,
  size = 14,
  ...props
}: SVGProps<SVGSVGElement> & { name: string; size?: number }) {
  const sharedShape = commonIconShape(name);
  return (
    <IconSvg size={size} {...props}>
      {sharedShape ? (
        sharedShape
      ) : name === "close" ? (
        <>
          <line x1="18" y1="6" x2="6" y2="18" />
          <line x1="6" y1="6" x2="18" y2="18" />
        </>
      ) : name === "plus" ? (
        <>
          <line x1="12" y1="5" x2="12" y2="19" />
          <line x1="5" y1="12" x2="19" y2="12" />
        </>
      ) : name === "clock" ? (
        <>
          <circle cx="12" cy="12" r="10" />
          <polyline points="12 6 12 12 14 14" />
        </>
      ) : name === "activity" || ["signal", "kill", "term"].includes(name) ? (
        <path d="M22 12h-4l-3 9L9 3l-3 9H2" />
      ) : name === "refresh" ? (
        <>
          <path d="M20 7v5h-5" />
          <path d="M4 17v-5h5" />
          <path d="M6 7a7 7 0 0 1 11-1l3 6M4 12l3 6a7 7 0 0 0 11-1" />
        </>
      ) : name === "compact" ? (
        <>
          <path d="M4 14h6v6" />
          <path d="M20 10h-6V4" />
          <path d="m14 10 7-7" />
          <path d="m3 21 7-7" />
        </>
      ) : ["shell", "pty", "terminal", "exec"].includes(name) ? (
        <>
          <polyline points="4 17 10 11 4 5" />
          <line x1="12" y1="19" x2="20" y2="19" />
        </>
      ) : name === "folder" ? (
        <path d="M3 7V5a2 2 0 0 1 2-2h5l2 3h7a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" />
      ) : ["read", "write", "file"].includes(name) ? (
        <>
          <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
          <polyline points="14 2 14 8 20 8" />
        </>
      ) : ["edit", "patch"].includes(name) ? (
        <>
          <path d="M11 4H4a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7" />
          <path d="M18.5 2.5a2.121 2.121 0 0 1 3 3L12 15l-4 1 1-4 9.5-9.5z" />
        </>
      ) : ["search", "glob", "grep", "find"].includes(name) ? (
        <>
          <circle cx="11" cy="11" r="8" />
          <line x1="21" y1="21" x2="16.65" y2="16.65" />
        </>
      ) : ["question", "ask"].includes(name) ? (
        <>
          <circle cx="12" cy="12" r="10" />
          <path d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3" />
          <line x1="12" y1="17" x2="12.01" y2="17" />
        </>
      ) : (
        <path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z" />
      )}
    </IconSvg>
  );
}
