import { CommandError, type ApiClient } from "../../client/api";
import { forgetProjectQuarantine } from "../../client/host-quarantine";
import type {
  AppAction,
  AppState,
  NativeProject,
  NativeSession,
  NativeSubscription,
} from "../../client/types";
import { t } from "../../i18n";

export interface PopupDispatchContext {
  getState: () => AppState;
  update: (value: Partial<AppState>) => void;
  getApi: () => ApiClient;
  getLifecycle: () => number;
  getSubscription: () => NativeSubscription | null;
  hasSessionWatch: () => boolean;
  hostScope: () => string | null;
  bumpHostAttempt: () => void;
  bumpChildRead: () => void;
  call: <T = any>(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
  ) => Promise<T>;
  upsert: (session: NativeSession) => void;
  newChat: (activateBrowser?: boolean) => void | Promise<void>;
  forgetSession: (id: string) => void;
  refreshDraftDefaults: () => Promise<void>;
  compact: (instruction: string) => Promise<void>;
  toast: (text: string, kind?: string) => void;
  dispatch: (action: AppAction) => Promise<any>;
}

export async function handlePopupDispatch(
  ctx: PopupDispatchContext,
  action: AppAction,
): Promise<boolean> {
  const state = ctx.getState();
  switch (action.type) {
    case "OpenMenu":
      ctx.update({ menuSession: action.value });
      return true;
    case "CloseMenu":
      ctx.update({ menuSession: null });
      return true;
    case "OpenProjectMenu":
      ctx.update({ menuProject: action.value });
      return true;
    case "CloseProjectMenu":
      ctx.update({ menuProject: null });
      return true;
    case "DeleteProjectGroup":
    case "RenameProjectGroup": {
      const project = state.projects.find((item) => item.id === action.value);
      if (!project) throw Error(t("error.project.unknownAssigned"));
      ctx.update({
        menuProject: null,
        popup: {
          type:
            action.type === "DeleteProjectGroup"
              ? "deleteProject"
              : "renameProject",
          projectId: project.id,
          title: project.name,
        },
      });
      return true;
    }
    case "OpenRename":
    case "OpenDelete":
    case "OpenArchive":
    case "OpenCompact": {
      const id = action.value || state.sessionId;
      if (
        action.type === "OpenCompact" &&
        id &&
        id === state.sessionId &&
        state.agentInitRetryRequired
      ) {
        ctx.update({ menuSession: null });
        return true;
      }
      const session = state.sessions.find((s) => s.id === id);
      ctx.update({
        menuSession: null,
        popup: {
          type:
            action.type === "OpenRename"
              ? "rename"
              : action.type === "OpenCompact"
                ? "compact"
                : action.type === "OpenArchive"
                  ? "archive"
                  : "delete",
          sessionId: id,
          title: session?.title ?? "",
          revision: session?.revision,
          instruction: "",
          ...(action.type === "OpenDelete" &&
          id &&
          id === state.sessionId &&
          (state.agentInitRetryRequired ||
            state.transcript.sessionStatus === "faulted")
            ? { forceDelete: true }
            : {}),
        },
      });
      return true;
    }
    case "SetPopupTitle":
      if (
        state.popup.type === "rename" ||
        state.popup.type === "renameProject"
      )
        ctx.update({ popup: { ...state.popup, title: action.value } });
      return true;
    case "SetCompactInstruction":
      if (state.popup.type === "compact")
        ctx.update({ popup: { ...state.popup, instruction: action.value } });
      return true;
    case "DismissPopup":
    case "CloseRemoteConnectDialog":
    case "CloseSubAgentDetail":
      if (state.popup.pending) return true;
      ctx.bumpChildRead();
      ctx.update({ popup: { type: "none" } });
      return true;
    case "ConfirmPopup": {
      const popup = state.popup;
      if (popup.pending || popup.type === "none") return true;
      const force = action.force === true;
      const cycle = ctx.getLifecycle();
      const pendingPopup = { ...popup, pending: true };
      ctx.update({ popup: pendingPopup });
      const current = () => cycle === ctx.getLifecycle();
      const closePopup = () => {
        if (current() && ctx.getState().popup === pendingPopup)
          ctx.update({ popup: { type: "none" } });
      };
      try {
        if (popup.type === "renameProject") {
          const project = await ctx.call<NativeProject>("project.rename", {
            project_id: popup.projectId,
            name: popup.title.trim(),
          });
          if (!current()) return true;
          const curState = ctx.getState();
          ctx.update({
            projects: curState.projects.map((p) =>
              p.id === project.id ? project : p,
            ),
            knownProjects: curState.knownProjects.map((p) =>
              p.id === project.id
                ? { ...project, path: p.path ?? project.root }
                : p,
            ),
            draftWorkspace:
              curState.draftWorkspace.projectId === project.id
                ? { ...curState.draftWorkspace, label: project.name }
                : curState.draftWorkspace,
          });
        } else if (popup.type === "deleteProject") {
          const curState = ctx.getState();
          const sub = ctx.getSubscription();
          const selectedId = curState.sessionId;
          const deletingSelected =
            curState.sessions.some(
              (session) =>
                session.id === selectedId &&
                session.projectID === popup.projectId,
            ) ||
            (sub?.snapshot.session.id === selectedId &&
              sub?.snapshot.session.project_id === popup.projectId);
          try {
            await ctx.call(
              "project.delete",
              force
                ? { project_id: popup.projectId, force: true }
                : { project_id: popup.projectId },
            );
          } catch (error) {
            if (
              !force &&
              !(error instanceof CommandError && error.code === "teamwork_host_in_use")
            ) {
              if (!current() || ctx.getState().popup !== pendingPopup)
                return true;
              ctx.update({
                popup: {
                  ...popup,
                  pending: false,
                  forceDelete: true,
                  deleteError:
                    error instanceof Error ? error.message : String(error),
                },
              });
              return true;
            }
            throw error;
          }
          if (!current()) return true;
          forgetProjectQuarantine(ctx.hostScope(), popup.projectId);
          closePopup();
          const afterDelete = ctx.getState();
          const subAfter = ctx.getSubscription();
          const activeDeleted =
            (deletingSelected && afterDelete.sessionId === selectedId) ||
            afterDelete.sessions.some(
              (session) =>
                session.id === afterDelete.sessionId &&
                session.projectID === popup.projectId,
            ) ||
            (subAfter?.snapshot.session.id === afterDelete.sessionId &&
              subAfter?.snapshot.session.project_id === popup.projectId);
          ctx.update({
            sessions: afterDelete.sessions.filter(
              (session) => session.projectID !== popup.projectId,
            ),
          });
          if (activeDeleted) ctx.newChat();
          if (ctx.getState().hostConnection?.projectId === popup.projectId) {
            ctx.bumpHostAttempt();
            // Deletion is already durable. Fencing starts synchronously;
            // relay teardown must not hold the successful confirmation open.
            void ctx.getApi().disconnectHost(true, { backendDetached: true });
            ctx.update({
              hostConnection: { state: "detached" },
              agents: [],
            });
          }
          const latest = ctx.getState();
          const projects = latest.projects.filter(
            (p) => p.id !== popup.projectId,
          );
          ctx.update({
            projects,
            knownProjects: latest.knownProjects.filter(
              (p) => p.id !== popup.projectId,
            ),
            draftWorkspace:
              latest.draftWorkspace.projectId === popup.projectId
                ? projects[0]
                  ? {
                      kind: "local",
                      projectId: projects[0].id,
                      path: projects[0].root,
                      label: projects[0].name,
                    }
                  : { kind: "browser_sandbox" }
                : latest.draftWorkspace,
          });
          void ctx.refreshDraftDefaults();
          try {
            const base = ctx.getApi().base;
            localStorage.removeItem(
              "microcrab.host-endpoint:" + base + popup.projectId,
            );
            if (
              localStorage.getItem("microcrab.host-project:" + base) ===
              popup.projectId
            )
              localStorage.removeItem("microcrab.host-project:" + base);
          } catch {}
        } else if (popup.type === "rename") {
          if (!popup.sessionId) return true;
          const session = await ctx.call<NativeSession>(
            "session.rename",
            { title: popup.title, expected_revision: popup.revision },
            popup.sessionId,
          );
          if (!current()) return true;
          ctx.upsert(session);
        } else if (popup.type === "archive") {
          if (!popup.sessionId) return true;
          let session: NativeSession;
          try {
            session = await ctx.call<NativeSession>(
              "session.archive",
              { expected_revision: popup.revision },
              popup.sessionId,
            );
          } catch (error) {
            if (!(error instanceof CommandError && error.outcomeUnknown))
              throw error;
            if (!current() || ctx.getState().popup !== pendingPopup) return true;
            // Archive is idempotent: replaying it reports the archived
            // session whether or not the lost attempt took effect.
            let replayed: NativeSession | undefined;
            try {
              replayed = await ctx.call<NativeSession>(
                "session.archive",
                { expected_revision: popup.revision },
                popup.sessionId,
              );
            } catch {
              // Failed replay cannot establish the mutation's outcome.
            }
            if (!current() || ctx.getState().popup !== pendingPopup) return true;
            if (
              !replayed ||
              replayed.id !== popup.sessionId ||
              replayed.archived !== true
            ) {
              ctx.toast(error.message);
              return true;
            }
            session = replayed;
          }
          if (!current() || ctx.getState().popup !== pendingPopup) return true;
          closePopup();
          ctx.upsert(session);
          ctx.update({ sessions: [...ctx.getState().sessions] });
          if (ctx.getState().sessionId === session.id) ctx.newChat();
        } else if (popup.type === "delete") {
          if (!popup.sessionId) return true;
          try {
            await ctx.call(
              "session.delete",
              force ? { force: true } : { expected_revision: popup.revision },
              popup.sessionId,
            );
          } catch (error) {
            if (
              error instanceof CommandError &&
              !error.outcomeUnknown &&
              error.code === "operation_failed" &&
              error.details?.quarantined === true
            ) {
              if (!current() || ctx.getState().popup !== pendingPopup)
                return true;
              const lines = [
                t(
                  error.details.sticky_failure === true
                    ? "sessionDelete.quarantinedSticky"
                    : "sessionDelete.quarantined",
                ),
              ];
              if (error.message.trim()) lines.push(error.message);
              const stages: Record<string, string> = {
                turn_owner: "sessionDelete.stage.turn_owner",
                tool_task_events: "sessionDelete.stage.tool_task_events",
                statistics_events: "sessionDelete.stage.statistics_events",
                naming: "sessionDelete.stage.naming",
                children: "sessionDelete.stage.children",
                client_tools: "sessionDelete.stage.client_tools",
                ledger: "sessionDelete.stage.ledger",
                aggregate: "sessionDelete.stage.aggregate",
                auditor: "sessionDelete.stage.auditor",
                session: "sessionDelete.stage.session",
                session_cleanup: "sessionDelete.stage.sessionCleanup",
                host_reconciliation: "sessionDelete.stage.hostReconciliation",
              };
              // Only the server's allowlisted diagnostic fields belong in this toast.
              const sessionFailure = error.details.session_cleanup_failure as
                | Record<string, unknown>
                | undefined;
              const reconciliationFailure = error.details
                .reconciliation_failure as
                | Record<string, unknown>
                | undefined;
              const failures = [
                {
                  stage: "session_cleanup",
                  code: sessionFailure?.code,
                  message: sessionFailure?.message,
                },
                {
                  stage: "host_reconciliation",
                  code: reconciliationFailure?.code,
                  message: reconciliationFailure?.message,
                },
                ...(Array.isArray(error.details.cleanup_failures)
                  ? error.details.cleanup_failures
                  : []),
              ];
              let shown = 0;
              for (const failure of failures) {
                if (
                  !failure ||
                  typeof failure.stage !== "string" ||
                  typeof failure.code !== "string" ||
                  typeof failure.message !== "string"
                )
                  continue;
                const stageKey = Object.hasOwn(stages, failure.stage)
                  ? stages[failure.stage]
                  : undefined;
                lines.push(
                  t("sessionDelete.cleanupFailure", {
                    stage: stageKey ? t(stageKey) : failure.stage,
                    code: failure.code,
                    message: failure.message,
                  }),
                );
                if (++shown === 12) break;
              }
              ctx.toast(lines.join("\n"));
              return true;
            }
            if (!(error instanceof CommandError && error.outcomeUnknown)) {
              if (!force) {
                if (!current() || ctx.getState().popup !== pendingPopup)
                  return true;
                ctx.update({
                  popup: {
                    ...popup,
                    pending: false,
                    forceDelete: true,
                    deleteError:
                      error instanceof Error ? error.message : String(error),
                  },
                });
                return true;
              }
              throw error;
            }
            // Deletion is idempotent for its owner: a replay is answered
            // from the tombstone whether or not the lost attempt landed.
            let confirmed = false;
            try {
              const replay = await ctx.call<{ deleted?: boolean }>(
                "session.delete",
                force ? { force: true } : { expected_revision: popup.revision },
                popup.sessionId,
              );
              confirmed = replay?.deleted === true;
            } catch {
              // The list stays the authority when the replay fails too.
            }
            if (!confirmed) {
              closePopup();
              ctx.toast(error.message);
              // With a list watch the server's `remove` (or nothing, if
              // the delete never landed) settles the row; no reload.
              if (!ctx.hasSessionWatch())
                void ctx.dispatch({ type: "RefreshSessions" });
              return true;
            }
          }
          if (!current() || ctx.getState().popup !== pendingPopup) return true;
          closePopup();
          const curBeforeDelete = ctx.getState();
          const wasSelected = curBeforeDelete.sessionId === popup.sessionId;
          ctx.update({
            sessions: curBeforeDelete.sessions.filter(
              (session) => session.id !== popup.sessionId,
            ),
          });
          if (wasSelected) ctx.newChat();
          ctx.forgetSession(popup.sessionId);
        } else if (popup.type === "compact") {
          if (popup.sessionId !== ctx.getState().sessionId)
            throw Error(t("composer.compact.unavailable"));
          await ctx.compact(popup.instruction ?? "");
          const latestPopup = ctx.getState().popup;
          if (
            latestPopup !== popup &&
            (latestPopup.type !== "compact" ||
              latestPopup.sessionId !== popup.sessionId)
          )
            return true;
        }
        if (!current()) return true;
        closePopup();
        ctx.update({ sessions: [...ctx.getState().sessions] });
        return true;
      } catch (error) {
        if (!current()) return true;
        throw error;
      } finally {
        if (current() && ctx.getState().popup === pendingPopup)
          ctx.update({ popup: { ...pendingPopup, pending: false } });
      }
    }
    default:
      return false;
  }
}
