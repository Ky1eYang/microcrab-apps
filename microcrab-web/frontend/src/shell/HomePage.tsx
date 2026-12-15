import { useEffect, useRef } from "react";
import { useAppFields } from "../state";
import { Composer } from "../features/composer";
import { RecentSessions } from "../features/home/RecentSessions";
import { WorkspacePicker } from "../features/home/WorkspacePicker";
import { t } from "../i18n";
import "../styles/home-page.css";

export function HomePage() {
  const { state, dispatch } = useAppFields([
    "showWorkspaceDropdown",
    "connection",
    "apiBase",
    "resolvedLocale",
    "savedCreations",
  ]);
  const close = useRef(dispatch);
  const checking = state.savedCreations.some((item) => item.checking);
  close.current = dispatch;
  useEffect(
    () => () => {
      void close.current({ type: "CloseDropdowns" });
    },
    [],
  );
  return (
    <div
      className="home-page-container"
      onClick={() => state.showWorkspaceDropdown && dispatch({ type: "CloseDropdowns" })}
    >
      <div className="home-center-stage">
        <WorkspacePicker />
        <Composer />
        {state.savedCreations.map((entry) => (
          <div className="saved-creation" key={entry.operationId} data-testid="saved-creation">
            <details>
              <summary>{t("conversation.savedCreation")} · {entry.operationId.slice(0, 8)}</summary>
              <div>{entry.composer}</div>
              {entry.composerImages.map((image) => (
                <img key={image.id} src={image.previewUrl} alt={image.name} />
              ))}
            </details>
            {entry.reason && <div role="status">{entry.reason}</div>}
            <button className="creation-action" data-testid="check-creation" disabled={checking}
              onClick={() => dispatch({ type: "CheckCreation", value: entry.operationId })}>
              {t(entry.rejected || entry.persistedSessionId ? "conversation.restoreDraft" : "conversation.checkCreation")}
            </button>
          </div>
        ))}
        {state.connection === "disconnected" && (
          <p className="home-disconnected-hint">
            {t("home.backendOffline", { api: state.apiBase })}
          </p>
        )}
        <RecentSessions />
      </div>
    </div>
  );
}
