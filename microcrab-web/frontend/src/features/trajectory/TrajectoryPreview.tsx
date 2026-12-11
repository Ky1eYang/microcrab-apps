import { useEffect, useState } from "react";
import { ContentViewer } from "../content-inspection/ContentViewer";
import { ContentDialog } from "../ContentDialog";
import { t } from "../../i18n";
import { Icon } from "../shared";
import { hasRequestDelta, itemTitle, toolNumber, type TrajectoryItem } from "./model";

export function TrajectoryTitle({ item }: { item: TrajectoryItem }) {
  const number = toolNumber(item);
  const sent = hasRequestDelta(item);
  return (
    <span className="trajectory-title" title={itemTitle(item)}>
      <span className="trajectory-title-text">{item.label}</span>
      {number && <span className="trajectory-title-number">{number}</span>}
      {sent && (
        <span
          className="trajectory-title-send"
          role="img"
          aria-label={t("timeline.requestSent")}
          title={t("timeline.requestSent")}
        >
          <Icon name="send" size={12} aria-hidden="true" />
        </span>
      )}
    </span>
  );
}

export function TrajectoryPreview({ text, title }: { text: string; title: string }) {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1200);
    return () => clearTimeout(timer);
  }, [copied]);
  const copy = async () => {
    setCopyFailed(false);
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
    } catch {
      setCopied(false);
      setCopyFailed(true);
    }
  };
  return (
    <div className="trajectory-content">
      <div className="trajectory-content-actions">
        <button
          type="button"
          className="trajectory-content-action"
          onClick={() => void copy()}
          aria-label={t(copied ? "content.copied" : "content.copy")}
          title={t(copied ? "content.copied" : "content.copy")}
        >
          <Icon name={copied ? "check" : "copy"} size={12} />
        </button>
        <button
          type="button"
          className="trajectory-content-action"
          data-testid="trajectory-content-expand"
          aria-label={t("content.expand")}
          title={t("content.expand")}
          onClick={() => setOpen(true)}
        >
          <Icon name="expand" size={12} />
        </button>
      </div>
      {copyFailed && <p role="alert">{t("contentViewer.copyFailed")}</p>}
      <div
        className="trajectory-content-body"
        role="region"
        aria-label={title}
        tabIndex={0}
      >
        <ContentViewer
          source={text}
          defaultFormat="markdown"
          title={title}
          controls={false}
        />
      </div>
      {open && (
        <ContentDialog maximizable title={title} onClose={() => setOpen(false)}>
          <ContentViewer source={text} defaultFormat="markdown" title={title} />
        </ContentDialog>
      )}
    </div>
  );
}

