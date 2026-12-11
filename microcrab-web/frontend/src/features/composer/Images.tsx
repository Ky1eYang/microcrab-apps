import { useEffect, useId, useRef, useState } from "react";
import { focusFirst, trapFocus } from "../../client/viewport";
import { t } from "../../i18n";
import { Icon } from "../shared";

interface ImageItem {
  id: string;
  name?: string;
  url?: string;
  fallbackUrl?: string;
  sourceOmitted?: boolean;
}

function useResilientImageSource({
  url,
  fallbackUrl,
  retryEpoch = 0,
  sourceOmitted = false,
  onCanonicalLoaded,
}: {
  url?: string;
  fallbackUrl?: string;
  retryEpoch?: number;
  sourceOmitted?: boolean;
  onCanonicalLoaded?: (fallbackUrl: string) => void;
}) {
  const canonicalUrl =
    url && url !== fallbackUrl && !url.startsWith("blob:") ? url : undefined;
  const [loadedUrl, setLoadedUrl] = useState<string>();
  const [failed, setFailed] = useState<{ url: string; epoch: number }>();

  useEffect(() => {
    if (sourceOmitted || !canonicalUrl || !fallbackUrl) return;
    let active = true;
    const probe = new Image();
    probe.referrerPolicy = "no-referrer";
    probe.onload = () => {
      if (!active) return;
      setLoadedUrl(canonicalUrl);
    };
    probe.onerror = () => {
      // Keep fallbackUrl visible; next retryEpoch re-runs this probe.
    };
    probe.src = canonicalUrl;
    return () => {
      active = false;
      probe.onload = null;
      probe.onerror = null;
    };
  }, [canonicalUrl, fallbackUrl, retryEpoch, sourceOmitted]);

  useEffect(() => {
    if (canonicalUrl && fallbackUrl && loadedUrl === canonicalUrl) {
      onCanonicalLoaded?.(fallbackUrl);
    }
  }, [canonicalUrl, fallbackUrl, loadedUrl, onCanonicalLoaded]);

  if (fallbackUrl && loadedUrl !== canonicalUrl) {
    return {
      displayUrl: fallbackUrl,
      unavailable: Boolean(sourceOmitted && !url),
      reportError: undefined,
    };
  }
  const activeUrl = canonicalUrl ?? url;
  const hasFailed = failed?.url === activeUrl && failed?.epoch === retryEpoch;
  return {
    displayUrl: activeUrl,
    unavailable: sourceOmitted || !activeUrl || hasFailed,
    reportError: activeUrl
      ? () => setFailed({ url: activeUrl, epoch: retryEpoch })
      : undefined,
  };
}

function imageName(image: ImageItem) {
  return image.name || t("composer.images.alt", { name: "" }).trim();
}

function UnavailableImage({ image }: { image: ImageItem }) {
  return (
    <span
      className="image-unavailable"
      role="img"
      aria-label={`${imageName(image)}${t("common.fieldSep")}${t("composer.images.unavailable")}`}
      data-testid="image-unavailable"
    >
      {t("composer.images.unavailable")}
    </span>
  );
}

function ImagePreview({
  image,
  opener,
  onClose,
  retryEpoch = 0,
  onCanonicalLoaded,
}: {
  image: ImageItem;
  opener: HTMLElement;
  onClose: () => void;
  retryEpoch?: number;
  onCanonicalLoaded?: (fallbackUrl: string) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const { displayUrl, unavailable, reportError } = useResilientImageSource({
    url: image.url,
    fallbackUrl: image.fallbackUrl,
    retryEpoch,
    sourceOmitted: image.sourceOmitted,
    onCanonicalLoaded,
  });

  useEffect(() => {
    const element = dialog.current;
    if (!element) return;
    // The browser top layer makes the underlying editor/conversation inert.
    // Close is controlled here so StrictMode cleanup cannot dismiss a reopened dialog.
    element.showModal();
    focusFirst(element);
    return () => {
      if (element.open) element.close();
      if (opener.isConnected) opener.focus();
    };
  }, [opener]);

  return (
    <dialog
      ref={dialog}
      className="image-preview-dialog"
      aria-labelledby={titleId}
      aria-modal="true"
      data-testid="image-preview-dialog"
      onCancel={(event) => {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          onClose();
        } else if (event.key === "Tab") {
          event.stopPropagation();
          trapFocus(dialog.current, event.nativeEvent);
        }
      }}
    >
      <div className="image-preview-header">
        <h2 id={titleId}>{imageName(image)}</h2>
        <button
          type="button"
          className="image-preview-close"
          aria-label={t("composer.images.close")}
          title={t("composer.images.close")}
          onClick={onClose}
        >
          <Icon name="close" aria-hidden="true" />
        </button>
      </div>
      <div className="image-preview-content">
        {unavailable || !displayUrl ? (
          <UnavailableImage image={image} />
        ) : (
          <img
            src={displayUrl}
            alt={imageName(image)}
            referrerPolicy="no-referrer"
            onError={reportError}
            data-testid="image-preview-original"
          />
        )}
      </div>
    </dialog>
  );
}

function ImageThumbnail({
  image,
  onPreview,
  onRemove,
  retryEpoch = 0,
  onCanonicalLoaded,
}: {
  image: ImageItem;
  onPreview: (opener: HTMLElement) => void;
  onRemove?: () => void;
  retryEpoch?: number;
  onCanonicalLoaded?: (fallbackUrl: string) => void;
}) {
  const { displayUrl, unavailable, reportError } = useResilientImageSource({
    url: image.url,
    fallbackUrl: image.fallbackUrl,
    retryEpoch,
    sourceOmitted: image.sourceOmitted,
    onCanonicalLoaded,
  });
  const name = imageName(image);
  return (
    <div className="image-attachment" role="listitem">
      {unavailable || !displayUrl ? (
        <UnavailableImage image={image} />
      ) : (
        <button
          type="button"
          className="image-thumbnail"
          aria-label={t("composer.images.preview", { name })}
          title={t("composer.images.preview", { name })}
          aria-haspopup="dialog"
          onClick={(event) => onPreview(event.currentTarget)}
          data-testid="image-preview-trigger"
        >
          <img
            src={displayUrl}
            alt={name}
            referrerPolicy="no-referrer"
            onError={reportError}
          />
        </button>
      )}
      {image.name && (
        <span
          className="image-attachment-name"
          title={image.name}
          aria-label={image.name}
        >
          {image.name}
        </span>
      )}
      {onRemove && (
        <button
          type="button"
          className="image-remove"
          aria-label={t("composer.images.remove", { name })}
          title={t("composer.images.remove", { name })}
          onClick={onRemove}
          data-testid="composer-image-remove"
        >
          <Icon name="close" aria-hidden="true" />
        </button>
      )}
    </div>
  );
}

function ImageRail({
  images,
  onRemove,
  composer = false,
  retryEpoch = 0,
  onCanonicalLoaded,
}: {
  images: ImageItem[];
  onRemove?: (id: string) => void;
  composer?: boolean;
  retryEpoch?: number;
  onCanonicalLoaded?: (fallbackUrl: string) => void;
}) {
  const [preview, setPreview] = useState<{ id: string; opener: HTMLElement }>();
  // Resolve against current props; the owner retains URL lifetime responsibility.
  const selected = images.find((image) => image.id === preview?.id);
  const selectedHasSource = Boolean(
    selected && (selected.fallbackUrl || (selected.url && !selected.sourceOmitted)),
  );
  useEffect(() => {
    if (preview && !selectedHasSource) {
      setPreview(undefined);
    }
  }, [preview, selectedHasSource]);
  if (!images.length) return null;
  return (
    <>
      <div
        className={`image-rail${composer ? " composer-image-rail" : " conversation-image-rail"}`}
        role="list"
        data-testid={composer ? "composer-images" : "conversation-images"}
      >
        {images.map((image) => (
          <ImageThumbnail
            key={image.id}
            image={image}
            onPreview={(opener) => setPreview({ id: image.id, opener })}
            onRemove={onRemove ? () => onRemove(image.id) : undefined}
            retryEpoch={retryEpoch}
            onCanonicalLoaded={onCanonicalLoaded}
          />
        ))}
      </div>
      {preview && selected && selectedHasSource && (
        <ImagePreview
          image={selected}
          opener={preview.opener}
          onClose={() => setPreview(undefined)}
          retryEpoch={retryEpoch}
          onCanonicalLoaded={onCanonicalLoaded}
        />
      )}
    </>
  );
}

export function ComposerImages({
  images,
  onRemove,
}: {
  images: { id: string; name: string; mediaType: string; previewUrl: string }[];
  onRemove: (id: string) => void;
}) {
  return (
    <ImageRail
      composer
      images={images.map((image) => ({
        id: image.id,
        name: image.name,
        url: image.previewUrl,
      }))}
      onRemove={onRemove}
    />
  );
}

export function ConversationImages({
  images,
  retryEpoch = 0,
  onCanonicalLoaded,
}: {
  images: {
    partId?: string;
    mime?: string;
    url?: string;
    fallbackUrl?: string;
    name?: string;
    sourceOmitted?: boolean;
  }[];
  retryEpoch?: number;
  onCanonicalLoaded?: (fallbackUrl: string) => void;
}) {
  return (
    <ImageRail
      images={images.map((image, index) => ({
        ...image,
        id: image.partId || `image-${index}`,
      }))}
      retryEpoch={retryEpoch}
      onCanonicalLoaded={onCanonicalLoaded}
    />
  );
}
