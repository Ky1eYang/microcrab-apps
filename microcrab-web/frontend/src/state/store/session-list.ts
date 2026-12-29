import type { ApiClient } from "../../client/api";
import { reportDiagnostic } from "../../client/diagnostics";
import { sessionView } from "../../client/projector";
import type {
  AppState,
  NativeOwnerEvent,
  NativeSession,
  NativeSessionList,
  NativeSubscription,
} from "../../client/types";
import { t } from "../../i18n";

export interface SessionListDeps {
  getState: () => AppState;
  update: (value: Partial<AppState>) => void;
  getApi: () => ApiClient;
  getLifecycle: () => number;
  getSubscription: () => NativeSubscription | null;
  supports: (method: string) => boolean;
  call: <T = any>(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
  ) => Promise<T>;
  toast: (text: string, kind?: string) => void;
  clearImageFallbacks: (sessionId: string) => void;
}

/** Owns the owner-level sessions list watch, incremental deltas, and unavailable-session notices. */
export class SessionListController {
  private sessionWatch: {
    id: string;
    generation: string;
    sequence: number;
    buffer: NativeOwnerEvent[] | null;
  } | null = null;
  private sessionWatchTicket = 0;
  private earlyListEvents: NativeOwnerEvent[] = [];
  private unavailableSessions = new Map<string, string>();
  private unavailableLifecycle = -1;

  constructor(private readonly deps: SessionListDeps) {}

  hasWatch(): boolean {
    return !!this.sessionWatch;
  }

  clearWatch() {
    this.sessionWatchTicket++;
    this.sessionWatch = null;
    this.earlyListEvents = [];
  }

  reset() {
    this.clearWatch();
    this.unavailableSessions.clear();
    this.unavailableLifecycle = -1;
  }

  /** Start (or restart) the owner-level list watch; false when unavailable. */
  async watch(current: () => boolean = () => true) {
    const ticket = ++this.sessionWatchTicket;
    this.sessionWatch = null;
    if (!this.deps.supports("sessions.watch")) return false;
    try {
      const result = await this.deps.getApi().request<{
        subscription_id: string;
        generation: string;
        sequence: number;
      }>("sessions.watch", {}, undefined);
      if (!current() || ticket !== this.sessionWatchTicket) return false;
      this.sessionWatch = {
        id: result.subscription_id,
        generation: result.generation,
        sequence: result.sequence,
        buffer: [],
      };
      const early = this.earlyListEvents.filter(
        (event) => event.subscription_id === result.subscription_id,
      );
      this.earlyListEvents = [];
      for (const event of early) this.receive(event);
      return true;
    } catch (error) {
      if (current() && ticket === this.sessionWatchTicket)
        reportDiagnostic("store", "sessions.watch", error, undefined, "warn");
      return false;
    }
  }

  /** Apply increments that arrived while the initial list was loading. */
  flush() {
    const watch = this.sessionWatch;
    if (!watch?.buffer) return;
    const buffered = watch.buffer;
    watch.buffer = null;
    for (const event of buffered) this.applyChange(event);
  }

  /** Full list reload: only on demand or when the watch must resync. */
  async reload() {
    const lifecycle = this.deps.getLifecycle();
    await this.watch(() => lifecycle === this.deps.getLifecycle());
    const result = await this.deps.call<NativeSessionList>(
      "session.list",
      {},
      undefined,
    );
    if (lifecycle !== this.deps.getLifecycle()) return;
    this.deps.update({
      sessions: result.items
        .filter((s) => !s.archived)
        .map((s) => sessionView(this.preserveSelectedMode(s))),
    });
    this.reportUnavailable(result.unavailable);
    this.flush();
  }

  /** Route an owner-level list event; true when it was one. */
  receive(event: NativeOwnerEvent) {
    const watch = this.sessionWatch;
    if (!watch || event.subscription_id !== watch.id) {
      if (
        event.event === "sessions.changed" ||
        event.event === "session.cleanup_failed" ||
        (event.event === "resync_required" && event.session_id === "")
      ) {
        if (!watch && this.earlyListEvents.length < 256)
          this.earlyListEvents.push(event);
        return true;
      }
      return false;
    }
    if (
      event.generation !== watch.generation ||
      event.sequence !== watch.sequence + 1 ||
      event.event === "resync_required"
    ) {
      this.sessionWatch = null;
      void this.reload().catch((error) => this.deps.toast(String(error)));
      return true;
    }
    watch.sequence = event.sequence;
    if (watch.buffer) watch.buffer.push(event);
    else this.applyChange(event);
    return true;
  }

  reportUnavailable(
    entries: NativeSessionList["unavailable"],
    replace = true,
  ) {
    const lifecycle = this.deps.getLifecycle();
    if (this.unavailableLifecycle !== lifecycle) {
      this.unavailableSessions.clear();
      this.unavailableLifecycle = lifecycle;
    }
    const changed = entries.filter(
      (entry) => this.unavailableSessions.get(entry.id) !== entry.reason,
    );
    if (replace) this.unavailableSessions.clear();
    for (const entry of entries)
      this.unavailableSessions.set(entry.id, entry.reason);
    if (changed.length)
      this.deps.toast(
        t("toast.sessionsUnavailable", {
          count: this.unavailableSessions.size,
          details: changed
            .map((entry) => `${entry.id}: ${entry.reason}`)
            .join("\n"),
        }),
        "error",
      );
  }

  applyChange(event: NativeOwnerEvent) {
    if (event.event === "session.cleanup_failed") {
      this.deps.toast(t("toast.sessionCleanupFailed"));
      return;
    }
    if (event.event !== "sessions.changed") return;
    const data = event.data;
    if (data.op === "unavailable") {
      this.reportUnavailable(
        [{ id: data.session_id, reason: data.error.message }],
        false,
      );
      this.deps.update({
        sessions: this.deps
          .getState()
          .sessions.filter((s) => s.id !== data.session_id),
      });
      return;
    }
    if (data.op === "remove") {
      this.deps.clearImageFallbacks(data.session_id);
      this.unavailableSessions.delete(data.session_id);
      if (!this.deps.getState().sessions.some((s) => s.id === data.session_id))
        return;
      this.deps.update({
        sessions: this.deps
          .getState()
          .sessions.filter((s) => s.id !== data.session_id),
      });
      return;
    }
    if (data.op !== "upsert" || typeof data.session?.id !== "string") return;
    this.unavailableSessions.delete(data.session.id);
    const existing = this.deps
      .getState()
      .sessions.find((s) => s.id === data.session.id);
    // A list item never moves backwards; equal revisions carry status changes.
    if (existing?.revision != null && existing.revision > data.session.revision)
      return;
    this.upsert(this.preserveSelectedMode(data.session));
    this.deps.update({ sessions: [...this.deps.getState().sessions] });
  }

  preserveSelectedMode(listed: NativeSession): NativeSession {
    // The owner list can report configuration without loading a Session's
    // selected Journal. Its null does not invalidate ordered Session metadata.
    const selected = this.deps.getSubscription()?.snapshot.session;
    return listed.configured_mode !== undefined &&
      listed.mode === null &&
      listed.id === this.deps.getState().sessionId &&
      selected?.id === listed.id
      ? { ...listed, mode: selected.mode }
      : listed;
  }

  upsert(session: NativeSession) {
    const view = sessionView(session);
    const state = this.deps.getState();
    state.sessions = state.sessions.filter((s) => s.id !== session.id);
    if (!session.archived) state.sessions.unshift(view);
  }
}
