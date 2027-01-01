import { useLayoutEffect, useRef } from "react";
import { useAppDispatch, useAppStore } from "../../state";
import type { DesktopNavigation } from "./navigation";

export function DesktopOverviewRestore({
  open,
  navigation,
  selected,
}: {
  open: boolean;
  navigation: DesktopNavigation | null;
  selected: { current: boolean };
}) {
  const store = useAppStore();
  const dispatch = useAppDispatch();
  const lastSession = useRef<string | null>(null);
  const saved = useRef<{
    sessionId: string | null;
    navigation: number | undefined;
  } | null>(null);
  const navigationRef = useRef(navigation);
  navigationRef.current = navigation;

  useLayoutEffect(() => {
    const remember = () => {
      if (saved.current) return;
      const state = store.getSnapshot();
      lastSession.current = state.page === "conversation" ? state.sessionId : null;
    };
    remember();
    const unsubscribe = store.subscribe(remember);
    return () => {
      unsubscribe();
    };
  }, [store]);

  useLayoutEffect(() => {
    if (open && !saved.current) {
      saved.current = {
        sessionId: lastSession.current,
        navigation: navigationRef.current?.seq,
      };
      selected.current = false;
      return;
    }
    if (!open && saved.current) {
      const previous = saved.current;
      saved.current = null;
      const state = store.getSnapshot();
      const explicit =
        selected.current || previous.navigation !== navigationRef.current?.seq;
      selected.current = false;
      if (
        !explicit &&
        previous.sessionId &&
        state.sessionId !== previous.sessionId &&
        !state.sessionAttachingId &&
        state.authSession?.authenticated &&
        state.sessions.some((session) => session.id === previous.sessionId)
      ) {
        void dispatch({ type: "Attach", value: previous.sessionId });
      } else if (
        !explicit &&
        previous.sessionId &&
        state.sessionId === previous.sessionId &&
        state.page === "home" &&
        !state.sessionAttachingId &&
        state.authSession?.authenticated
      ) {
        void dispatch({ type: "Attach", value: previous.sessionId });
      }
      const current = store.getSnapshot();
      lastSession.current =
        current.page === "conversation" ? current.sessionId : null;
    }
  }, [dispatch, open, selected, store]);

  return null;
}
