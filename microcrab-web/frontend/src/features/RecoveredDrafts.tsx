import { Suspense, lazy, useState, useSyncExternalStore } from "react";
import {
  discardRecoveredDrafts,
  recoveredDraftsSnapshot,
  subscribeRecoveredDrafts,
} from "../client/document-leave";
import { t } from "../i18n";
import { ContentDialog } from "./ContentDialog";

const ContentViewer = lazy(() =>
  import("./content-inspection/ContentViewer").then((m) => ({
    default: m.ContentViewer,
  })),
);

/** Outside the authenticated app: retained text has no save/effect authority. */
export function RecoveredDrafts() {
  const recovery = useSyncExternalStore(
    subscribeRecoveredDrafts,
    recoveredDraftsSnapshot,
  );
  const [confirm, setConfirm] = useState(false);
  if (!recovery) return null;
  return (
    <ContentDialog
      title={t("contentViewer.recoveredDrafts")}
      onClose={() => setConfirm(true)}
    >
      <div data-testid="recovered-document-drafts">
        <p className="settings-description">
          {t("contentViewer.recoveredNotice")}
        </p>
        {recovery.drafts.map((draft, index) => (
          <section key={index}>
            <h3>{draft.label}</h3>
            <Suspense fallback={null}>
              <ContentViewer
                source={draft.text}
                defaultFormat="raw"
                allowedFormats={["raw"]}
                title={draft.label}
              />
            </Suspense>
          </section>
        ))}
        {confirm && (
          <div role="alert">
            <p>{t("contentViewer.discardQuestion")}</p>
            <button className="ghost-btn" onClick={() => setConfirm(false)}>
              {t("contentViewer.keepDrafts")}
            </button>
            <button
              className="ghost-btn"
              onClick={() => {
                discardRecoveredDrafts();
                setConfirm(false);
              }}
            >
              {t("contentViewer.discard")}
            </button>
          </div>
        )}
      </div>
    </ContentDialog>
  );
}
