import { useLayoutEffect, useRef } from "react";
import { useAnswerVariantActions } from "../plugin-block-variants";
import { isDirectUserSource } from "../../client/input-source";
import { useConversationBlocks } from "./registry-context";
import type { NativeHistoryView, Transcript } from "../../client/types";
import { ActionBar, answerTokenUsage, retryEligible } from "../views";
import type { FeatureBlock } from "../shared";

export function assistantOutputOperation(block: FeatureBlock) {
  return block.role === "assistant"
    ? (block.preview?.operationId ?? block.operationId)
    : undefined;
}

export function ConversationActionBar({
  blocks: fallback,
  historyView,
  readOnly = false,
  user = false,
  retryOperationId,
  lifecycle,
  inboxActive,
  hasLaterOutput,
}: {
  blocks: FeatureBlock[];
  historyView?: NativeHistoryView;
  readOnly?: boolean;
  user?: boolean;
  retryOperationId?: string | null;
  lifecycle?: Transcript["turnLifecycle"];
  inboxActive?: boolean;
  hasLaterOutput?: (operationId: string) => boolean;
}) {
  const blocks = useConversationBlocks(fallback);
  const first = blocks[0];
  const texts = blocks.filter(
    (block) => block.kind === "text" && block.payload.text.trim(),
  );
  const answer = texts.length
    ? texts
    : blocks.filter(
        (block) => block.kind === "reasoning" && block.payload.text.trim(),
      );
  const variantActions = useAnswerVariantActions(answer);
  const observed = useRef<{ id?: string; pending: boolean }>({ pending: false });
  const output =
    user || readOnly
      ? undefined
      : [...blocks].reverse().find(assistantOutputOperation);
  const operationId = output && assistantOutputOperation(output);
  const exactLifecycle =
    lifecycle?.sessionId === output?.sessionId ? lifecycle : undefined;
  const receipt = operationId
    ? exactLifecycle?.operations[operationId]
    : undefined;
  const superseded = !!operationId && hasLaterOutput?.(operationId) === true;
  // A model round can validate before tools run. Its foreground receipt owns
  // settlement; a generic busy Session proves nothing about a historical row.
  const pending =
    !!operationId &&
    !superseded &&
    receipt !== "terminal" &&
    (receipt === "active" ||
      blocks.some(
        (block) =>
          assistantOutputOperation(block) === operationId &&
          block.stream === "streaming" &&
          (block.kind !== "tool" || block.tool?.status === "running"),
      ) ||
      (operationId.startsWith("inbox:") &&
        inboxActive === true &&
        observed.current.id === operationId &&
        observed.current.pending));
  useLayoutEffect(() => {
    observed.current = { id: operationId, pending };
  }, [operationId, pending]);
  // Results and operation feedback are not model responses. An unmatched tool
  // execution card likewise has no response authority, even if it has a clock.
  const response = user
    ? undefined
    : [...blocks].reverse().find(
        (block) => block.role === "assistant" && block.responseAdmission != null,
      );
  const lastSettled =
    !user && !readOnly && !pending && !blocks.some((block) => !!block.payload.failure)
      ? [...blocks]
          .reverse()
          .find(
            (block) =>
              !block.temporary &&
              !block.preview &&
              !block.payload.failure &&
              !["error", "cancelled", "stopped"].includes(block.stream ?? "") &&
              !!block.messageId &&
              block.role !== "user" &&
              (block.responseAdmission === "admitted" ||
                block.role === "assistant" ||
                block.kind === "tool"),
          )
      : undefined;
  return (
    <ActionBar
      user={user}
      pending={pending}
      answerAdmitted={response?.responseAdmission === "admitted"}
      text={user ? first.payload.text : variantActions.text}
      pluginActions={
        user || readOnly ? undefined : variantActions.pluginActions
      }
      pluginActionScope={variantActions.actionScope}
      timestamp={
        user
          ? (first.startedMs ?? first.endedMs)
          : response?.responseCompletedAtMs
      }
      forkTargetId={lastSettled?.messageId}
      revertId={
        user &&
        isDirectUserSource(first.payload.source) &&
        !readOnly &&
        !first.temporary
          ? first.messageId
          : undefined
      }
      retryId={
        !readOnly &&
        retryOperationId &&
        blocks.some((block) => retryEligible(block, retryOperationId)) &&
        !blocks.some(
          (block) =>
            !!block.payload.failure && retryEligible(block, retryOperationId),
        )
          ? retryOperationId
          : undefined
      }
      tokens={user ? undefined : answerTokenUsage(blocks, historyView)}
    />
  );
}

