import { PluginBlockSlots } from "../../plugins/PluginSidebar";
import { useConversationBlocks } from "./registry-context";
import { CompactionCommand } from "../CompactionCommand";
import { t } from "../../i18n";
import type { ConversationItem } from "./groupBlocks";
import {
  BlockView,
  CompactionSummaryCard,
  QuestionCard,
  SubagentAccordionGroup,
  ToolAccordionGroup,
  type ToolGroupPresentation,
} from "../views";
import { isCompactInstruction, type FeatureBlock } from "../shared";

export function renderPiece(
  item: ConversationItem,
  id?: string,
  readOnly = false,
  tools?: ToolGroupPresentation,
) {
  return (
    <SubscribedPiece item={item} id={id} readOnly={readOnly} tools={tools} />
  );
}
export function SubscribedPiece({
  item,
  id,
  readOnly,
  tools,
}: {
  item: ConversationItem;
  id?: string;
  readOnly: boolean;
  tools?: ToolGroupPresentation;
}) {
  const grouped = item.type === "tools" || item.type === "subagents";
  const renderBlockSlot = (
    block: FeatureBlock,
    placement: "before" | "after",
  ) => (
    <PluginBlockSlots
      blocks={[block]}
      readOnly={readOnly}
      placement={placement}
    />
  );
  const content =
    item.type === "tools" ? (
      <ToolAccordionGroup
        tools={item.blocks}
        {...tools}
        renderBlockSlot={renderBlockSlot}
      />
    ) : item.type === "subagents" ? (
      <SubagentAccordionGroup
        blocks={item.blocks}
        readOnly={readOnly}
        renderBlockSlot={renderBlockSlot}
      />
    ) : item.type === "compaction" ? (
      <SubscribedCompaction item={item} id={id} />
    ) : item.blocks[0].kind === "question" ? (
      item.blocks[0].payload.question && "questions" in item.blocks[0].payload.question ? (
        <QuestionCard value={item.blocks[0].payload.question} />
      ) : null
    ) : item.blocks[0].kind === "compact-command" ? (
      <CompactionCommand />
    ) : (
      <BlockView block={item.blocks[0]} readOnly={readOnly} />
    );
  return (
    <>
      <PluginBlockSlots
        blocks={item.blocks}
        readOnly={readOnly}
        placement="before"
        observeOnly={grouped}
      />
      {content}
      {!grouped && (
        <PluginBlockSlots blocks={item.blocks} readOnly={readOnly} />
      )}
    </>
  );
}
export function SubscribedCompaction({
  item,
  id,
}: {
  item: ConversationItem;
  id?: string;
}) {
  const members = useConversationBlocks(item.blocks);
  const first = members[0];
  const instruction = isCompactInstruction(first);
  const raw = first.payload.text.trim();
  const title =
    instruction &&
    raw &&
    ![
      "Compaction",
      t("compaction.title", undefined, "en"),
      t("compaction.title", undefined, "zh-CN"),
    ].includes(raw)
      ? raw.startsWith('Compaction with "') && raw.endsWith('"')
        ? raw.slice(17, -1)
        : raw
      : undefined;
  return (
    <CompactionSummaryCard
      id={id}
      title={
        title ? t("compaction.titleWith", { instruction: title }) : undefined
      }
      summary={instruction ? members[1]?.payload.text : first.payload.text}
      streaming={members.some((block) => block.stream === "streaming")}
      shadowedCount={item.shadowedCount}
    />
  );
}

