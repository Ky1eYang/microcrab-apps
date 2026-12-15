import { inlineImage } from "../../client/images";
import type {
  BlockAttachment,
  ComposerImage,
  NativePart,
  Transcript,
} from "../../client/types";

interface FallbackAttachment {
  sourceId?: string;
  fallbackUrl?: string;
  mime?: string;
  name?: string;
}

interface OperationFallbackEntry {
  scope: string;
  sessionId: string;
  operationId: string;
  messageId?: string;
  attachments: FallbackAttachment[];
}

function revokeBlobUrl(url: string | undefined): void {
  if (url?.startsWith("blob:")) URL.revokeObjectURL(url);
}

function cloneComposerBlob(image: ComposerImage): string | undefined {
  if (image.file) return URL.createObjectURL(image.file);
  if (image.data) {
    return URL.createObjectURL(
      new Blob([new Uint8Array(image.data)], { type: image.mediaType }),
    );
  }
  return undefined;
}

function clonePartBlob(part: NativePart): string | undefined {
  const source = part.source;
  if (
    source?.type === "data" &&
    Array.isArray(source.data) &&
    typeof source.media_type === "string"
  ) {
    return URL.createObjectURL(
      new Blob([new Uint8Array(source.data)], { type: source.media_type }),
    );
  }
  return undefined;
}

/**
 * Owns message-scoped object URLs that bridge composer clear to confirmed
 * canonical history image loads across transport reconnects.
 */
export class MessageImageFallbackRegistry {
  private entries = new Map<string, OperationFallbackEntry>();

  captureInitial(
    scope: string,
    sessionId: string,
    operationId: string,
    images: ComposerImage[],
  ): BlockAttachment[] {
    this.retireOperation(operationId);
    if (!images.length) return [];
    const attachments: FallbackAttachment[] = [];
    const blockAttachments: BlockAttachment[] = [];
    for (const image of images) {
      const fallbackUrl = cloneComposerBlob(image);
      attachments.push({
        sourceId: image.id,
        fallbackUrl,
        mime: image.mediaType,
        name: image.name,
      });
      blockAttachments.push({
        partId: image.id,
        name: image.name,
        mime: image.mediaType,
        url:
          fallbackUrl ??
          (image.data
            ? inlineImage(image.mediaType, image.data)
            : image.previewUrl),
        fallbackUrl,
      });
    }
    this.entries.set(operationId, {
      scope,
      sessionId,
      operationId,
      attachments,
    });
    return blockAttachments;
  }

  reconcileSubmittedParts(
    scope: string,
    sessionId: string,
    operationId: string,
    prepared: ComposerImage[],
    parts: NativePart[],
  ): BlockAttachment[] {
    const existing = this.entries.get(operationId);
    const reusable = new Map<string, string>();
    const unused = new Set<string>();
    if (existing) {
      for (const att of existing.attachments) {
        if (!att.fallbackUrl) continue;
        unused.add(att.fallbackUrl);
        if (att.sourceId) reusable.set(att.sourceId, att.fallbackUrl);
      }
    }

    const byAttachmentId = new Map<string, ComposerImage>();
    for (const image of prepared) {
      if (image.attachment?.id) byAttachmentId.set(image.attachment.id, image);
    }

    const nextAttachments: FallbackAttachment[] = [];
    const blockAttachments: BlockAttachment[] = [];
    let imageIndex = 0;

    for (const part of parts) {
      if (part.type !== "image") continue;
      const source = part.source;
      let fallbackUrl: string | undefined;
      let sourceId: string | undefined;
      let mime: string | undefined = part.media_type ?? undefined;
      let name: string | undefined;

      if (source?.type === "attachment") {
        const matched = byAttachmentId.get(source.attachment_id);
        if (matched) {
          sourceId = matched.id;
          mime = matched.mediaType;
          name = matched.name;
          const kept = reusable.get(matched.id);
          if (kept) {
            unused.delete(kept);
            fallbackUrl = kept;
          } else {
            fallbackUrl = cloneComposerBlob(matched);
          }
        }
      } else if (source?.type === "data") {
        mime = source.media_type;
        fallbackUrl = clonePartBlob(part);
      }

      if (fallbackUrl || !existing) {
        nextAttachments.push({ sourceId, fallbackUrl, mime, name });
        blockAttachments.push({
          partId: sourceId ?? `submitted-image-${imageIndex}`,
          name,
          mime,
          url:
            fallbackUrl ??
            (source?.type === "data" && Array.isArray(source.data)
              ? inlineImage(source.media_type, source.data)
              : undefined),
          fallbackUrl,
        });
      } else {
        nextAttachments.push({ mime, name });
        blockAttachments.push({
          partId: `submitted-image-${imageIndex}`,
          name,
          mime,
        });
      }
      imageIndex++;
    }

    for (const stale of unused) revokeBlobUrl(stale);

    if (nextAttachments.some((att) => Boolean(att.fallbackUrl))) {
      this.entries.set(operationId, {
        scope,
        sessionId,
        operationId,
        messageId: existing?.messageId,
        attachments: nextAttachments,
      });
    } else {
      this.entries.delete(operationId);
    }
    return blockAttachments;
  }

  promoteSession(scope: string, sessionId: string, operationId: string): void {
    const entry = this.entries.get(operationId);
    if (!entry) return;
    entry.scope = scope;
    entry.sessionId = sessionId;
  }

  retireOperation(operationId: string): void {
    const entry = this.entries.get(operationId);
    if (!entry) return;
    for (const att of entry.attachments) revokeBlobUrl(att.fallbackUrl);
    this.entries.delete(operationId);
  }

  retainSession(scope: string, sessionId: string | null): void {
    for (const [opId, entry] of this.entries) {
      if (entry.scope !== scope || entry.sessionId !== sessionId) {
        for (const att of entry.attachments) revokeBlobUrl(att.fallbackUrl);
        this.entries.delete(opId);
      }
    }
  }

  clearSession(sessionId: string): void {
    for (const [opId, entry] of this.entries) {
      if (entry.sessionId === sessionId) {
        for (const att of entry.attachments) revokeBlobUrl(att.fallbackUrl);
        this.entries.delete(opId);
      }
    }
  }

  clearAll(): void {
    for (const entry of this.entries.values()) {
      for (const att of entry.attachments) revokeBlobUrl(att.fallbackUrl);
    }
    this.entries.clear();
  }

  markCanonicalLoaded(fallbackUrl: string): boolean {
    let matched = false;
    for (const [opId, entry] of this.entries) {
      let changed = false;
      for (const att of entry.attachments) {
        if (att.fallbackUrl === fallbackUrl) {
          att.fallbackUrl = undefined;
          changed = true;
          matched = true;
        }
      }
      if (changed && entry.attachments.every((att) => !att.fallbackUrl)) {
        this.entries.delete(opId);
      }
    }
    revokeBlobUrl(fallbackUrl);
    return matched;
  }

  applyToTranscript(
    scope: string,
    sessionId: string,
    transcript: Transcript,
  ): void {
    const matchedOps = new Set<string>();
    const byMessage = new Map<string, OperationFallbackEntry>();
    const byOperation = new Map<string, OperationFallbackEntry>();
    for (const entry of this.entries.values()) {
      if (entry.scope !== scope || entry.sessionId !== sessionId) continue;
      byOperation.set(entry.operationId, entry);
      if (entry.messageId) byMessage.set(entry.messageId, entry);
    }
    if (!byOperation.size && !byMessage.size) return;

    for (const block of transcript.blocks) {
      if (block.role !== "user") continue;
      if (block.sessionId !== sessionId && block.sessionId !== "draft") continue;
      const entry =
        (block.operationId ? byOperation.get(block.operationId) : undefined) ??
        byMessage.get(block.messageId);
      if (!entry) continue;
      matchedOps.add(entry.operationId);
      if (!block.temporary && block.messageId) {
        entry.messageId = block.messageId;
      }
      if (!block.payload.attachments?.length) continue;
      block.payload.attachments = block.payload.attachments.map((att, index) => {
        const retained = entry.attachments[index];
        if (!retained?.fallbackUrl) return att;
        return {
          ...att,
          fallbackUrl: retained.fallbackUrl,
          sourceOmitted: att.url ? false : att.sourceOmitted,
        };
      });
    }

    // Release fallbacks whose canonical messages are no longer present in an
    // unbounded view of the active session.
    if (!transcript.displayWindowBounded) {
      for (const [opId, entry] of [...this.entries]) {
        if (
          entry.scope === scope &&
          entry.sessionId === sessionId &&
          entry.messageId &&
          !matchedOps.has(opId)
        ) {
          this.retireOperation(opId);
        }
      }
    }
  }
}
