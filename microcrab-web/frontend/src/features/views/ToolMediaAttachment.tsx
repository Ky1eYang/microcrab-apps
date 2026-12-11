import { useEffect, useState } from "react";
import type { BlockPayload } from "../../client/types";
import { t } from "../../i18n";

const PLAYABLE_MIME = new Set([
  "audio/aac",
  "audio/flac",
  "audio/mp4",
  "audio/mpeg",
  "audio/ogg",
  "audio/wav",
  "audio/webm",
  "audio/x-wav",
  "video/mp4",
  "video/ogg",
  "video/webm",
]);

type Attachment = NonNullable<BlockPayload["mediaAttachments"]>[number];

export function ToolMediaAttachment({
  attachment,
}: {
  attachment: Attachment;
}) {
  const {
    attachment_type: type,
    media_type: mime,
    data,
    partIndex,
  } = attachment;
  const [urls, setUrls] = useState<{
    data: Attachment["data"];
    mime: string;
    download: string;
    preview?: string;
  }>();
  const [failedPreview, setFailedPreview] = useState<string>();
  useEffect(() => {
    const blob = new Blob([Uint8Array.from(data)], {
      type: "application/octet-stream",
    });
    const download = URL.createObjectURL(blob);
    const preview =
      type !== "binary" &&
      PLAYABLE_MIME.has(mime) &&
      document.createElement(type).canPlayType(mime)
        ? URL.createObjectURL(blob.slice(0, blob.size, mime))
        : undefined;
    setUrls({ data, mime, download, preview });
    return () => {
      URL.revokeObjectURL(download);
      if (preview) URL.revokeObjectURL(preview);
    };
  }, [data, mime, type]);

  if (urls?.data !== data || urls.mime !== mime) return null;
  const preview = urls.preview !== failedPreview ? urls.preview : undefined;
  const label = t(`tools.attachment.${type}`);
  const previewProps = {
    controls: true,
    controlsList: "nodownload",
    preload: "metadata",
    src: preview,
    "aria-label": label,
    onError: () => setFailedPreview(preview),
  };
  return (
    <div className="tool-media-attachment" data-testid="tool-media-attachment">
      <div>
        {t("tools.attachment.details", { label, mime, bytes: data.length })}
      </div>
      {preview && type === "audio" && <audio {...previewProps} />}
      {preview && type === "video" && <video {...previewProps} playsInline />}
      {!preview && <div>{t("tools.attachment.previewUnavailable")}</div>}
      <a href={urls.download} download={`attachment-${partIndex + 1}.bin`}>
        {t("tools.attachment.download")}
      </a>
    </div>
  );
}
