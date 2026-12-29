import { Suspense, lazy } from "react";
import { useAppFields } from "../state";
import { t } from "../i18n";
import { ModalOverlay } from "../ui/Dialog";
import { Icon } from "./shared";

const SettingsDialog = lazy(() =>
  import("./popups/SettingsDialog").then((m) => ({ default: m.SettingsDialog })),
);
const RemoteConnectDialog = lazy(() =>
  import("./popups/RemoteConnectDialog").then((m) => ({ default: m.RemoteConnectDialog })),
);
const SearchDialog = lazy(() =>
  import("./popups/SearchDialog").then((m) => ({ default: m.SearchDialog })),
);
const ModelDialog = lazy(() =>
  import("./popups/SearchDialog").then((m) => ({ default: m.ModelDialog })),
);
const SessionPermissionsDialog = lazy(() =>
  import("./popups/SessionPermissionsDialog").then((m) => ({ default: m.SessionPermissionsDialog })),
);
const ProjectSettingsDialog = lazy(() =>
  import("./popups/ProjectSettingsDialog").then((m) => ({ default: m.ProjectSettingsDialog })),
);
const TeamworkSettingsDialog = lazy(() =>
  import("./popups/TeamworkSettingsDialog").then((m) => ({ default: m.TeamworkSettingsDialog })),
);

export function PopupView() {
  const { state, dispatch } = useAppFields([
    "popup",
    "compactInflight",
    "resolvedLocale",
  ]);
  const p = state.popup;
  if (p.type === "none") return null;
  if (p.type === "settings")
    return (
      <Suspense fallback={null}>
        <SettingsDialog />
      </Suspense>
    );
  if (p.type === "sessionPermissions")
    return (
      <Suspense fallback={null}>
        <SessionPermissionsDialog key={`${p.sessionId}:${p.requestId}`} />
      </Suspense>
    );
  if (p.type === "projectSettings")
    return (
      <Suspense fallback={null}>
        <ProjectSettingsDialog />
      </Suspense>
    );
  if (p.type === "teamworkSettings")
    return (
      <Suspense fallback={null}>
        <TeamworkSettingsDialog />
      </Suspense>
    );
  if (p.type === "remoteConnect" || p.type === "createProject")
    return (
      <Suspense fallback={null}>
        <RemoteConnectDialog
          key={`${p.type}:${p.type === "remoteConnect" ? p.projectId : ""}`}
        />
      </Suspense>
    );
  if (p.type === "search")
    return (
      <Suspense fallback={null}>
        <SearchDialog />
      </Suspense>
    );
  if (p.type === "modelSelect")
    return (
      <Suspense fallback={null}>
        <ModelDialog />
      </Suspense>
    );
  if (p.type === "subagentDetail") return null;
  const projectDelete = p.type === "deleteProject",
    projectRename = p.type === "renameProject",
    deleting = p.type === "delete",
    archiving = p.type === "archive",
    archive = deleting || archiving || projectDelete,
    compact = p.type === "compact";
  const heading = projectDelete
    ? t("popup.deleteProject.title")
    : projectRename
      ? t("popup.renameProject.title")
      : archiving
        ? t("popup.archiveSession.title")
        : deleting
          ? t("popup.deleteSession.title")
          : archive
            ? t("popup.deleteSession.title")
            : compact
              ? t("composer.compact.title")
              : t("popup.renameSession.title");
  return (
    <ModalOverlay ariaLabel={heading} busy={p.pending === true}>
      <div className="dialog-header">
        <h2>{heading}</h2>
        <button
          className="settings-close-btn"
          aria-label={t("popup.close")}
          disabled={p.pending === true}
          onClick={() => dispatch({ type: "DismissPopup" })}
        >
          <Icon name="close" size={16} />
        </button>
      </div>
      {projectDelete ? (
        <p>{t("popup.deleteProject.warning", { title: p.title ?? "" })}</p>
      ) : archiving ? (
        <p>{t("popup.archiveSession.warning", { title: p.title ?? "" })}</p>
      ) : deleting ? (
        <p>{t("popup.deleteSession.warning", { title: p.title ?? "" })}</p>
      ) : compact ? (
        <textarea
          aria-label={t("composer.compact.instruction")}
          value={p.instruction ?? ""}
          disabled={p.pending === true || state.compactInflight}
          placeholder={t("composer.compact.placeholder")}
          onChange={(event) =>
            dispatch({
              type: "SetCompactInstruction",
              value: event.target.value,
            })
          }
        />
      ) : (
        <input
          className="text-input"
          aria-label={t(
            projectRename ? "popup.projectName" : "popup.sessionTitle",
          )}
          value={p.title}
          disabled={p.pending === true}
          onChange={(event) =>
            dispatch({ type: "SetPopupTitle", value: event.target.value })
          }
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing || event.keyCode === 229) return;
            if (event.key === "Enter") dispatch({ type: "ConfirmPopup" });
            else if (event.key === "Escape") dispatch({ type: "DismissPopup" });
          }}
        />
      )}
      {(deleting || projectDelete) && p.deleteError ? (
        <p role="alert" data-testid="popup-delete-error">
          {p.deleteError}
        </p>
      ) : null}
      {(deleting || projectDelete) && p.forceDelete ? (
        <p>
          {t(
            projectDelete
              ? "popup.deleteProject.forceHint"
              : "popup.deleteSession.forceHint",
          )}
        </p>
      ) : null}
      <div className="dialog-actions">
        <button
          className="ghost-btn"
          disabled={p.pending === true}
          onClick={() => dispatch({ type: "DismissPopup" })}
        >
          {t("popup.cancel")}
        </button>
        <button
          className={deleting || projectDelete ? "danger-btn" : "primary-btn"}
          disabled={p.pending === true}
          onClick={() => dispatch({ type: "ConfirmPopup" })}
        >
          {deleting || projectDelete
            ? t(p.pending ? "popup.deleting" : "popup.delete")
            : archiving
              ? t(p.pending ? "popup.archiving" : "popup.archive")
              : compact
                ? t("composer.compact.confirm")
                : t("popup.save")}
        </button>
        {(deleting || projectDelete) && p.forceDelete ? (
          <button
            className="danger-btn"
            data-testid="popup-force-delete"
            disabled={p.pending === true}
            onClick={() => dispatch({ type: "ConfirmPopup", force: true })}
          >
            {t(p.pending ? "popup.forceDeleting" : "popup.forceDelete")}
          </button>
        ) : null}
      </div>
    </ModalOverlay>
  );
}
