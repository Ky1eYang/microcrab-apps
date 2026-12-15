import { useState, type CSSProperties } from "react";
import { t } from "../../i18n";
import { Icon, isCompactInstruction, type FeatureBlock } from "../shared";
import { useConversationBlocks } from "./registry-context";

function shortSummary(text: string, max = 40) {
  let line =
    text
      .trim()
      .split("\n")
      .find((l) => l.trim())
      ?.trim() ?? t("conversation.noPromptText");
  const sentence = line.match(/^.*?[。！？!?]/u)?.[0];
  if (sentence && [...sentence].length >= 5) line = sentence;
  return [...line].length > max
    ? [...line].slice(0, max).join("") + "..."
    : line;
}
export interface NavTurn {
  blockId: string;
  index: number;
  block: FeatureBlock;
}
export function TurnNavigator({
  turns,
  active,
  onNavigate,
  busy = false,
  canLoadOlder = false,
  loadingOlder = false,
  onLoadOlder,
}: {
  turns: NavTurn[];
  active: number;
  onNavigate: (index: number) => void;
  busy?: boolean;
  canLoadOlder?: boolean;
  loadingOlder?: boolean;
  onLoadOlder: () => void;
}) {
  const blocks = useConversationBlocks(turns.map((turn) => turn.block));
  const summaries = blocks.map((block) =>
    isCompactInstruction(block)
      ? block.payload.text.startsWith('Compaction with "')
        ? t("compaction.titleWith", {
            instruction: shortSummary(block.payload.text.slice(17, -1), 30),
          })
        : t("compaction.title")
      : shortSummary(block.payload.text),
  );
  const [hovered, setHovered] = useState<number | null>(null);
  const [center, setCenter] = useState(50);
  if (turns.length < 2 && !canLoadOlder) return null;
  return (
    <nav
      className="turn-navigator-rail"
      aria-label={t("conversation.turnNav")}
      onMouseLeave={() => setHovered(null)}
    >
      <div className="turn-navigator-scroller">
        {canLoadOlder && (
          <button
            className="turn-navigator-mark"
            type="button"
            aria-label={t(
              loadingOlder
                ? "conversation.loadingEarlier"
                : "conversation.loadEarlier",
            )}
            title={t("conversation.loadEarlier")}
            disabled={loadingOlder}
            onClick={onLoadOlder}
          >
            <Icon name="clock" size={14} />
          </button>
        )}
        {turns.map((turn, index) => (
          <button
            key={turn.blockId}
            className="turn-navigator-mark"
            type="button"
            data-active={active === index}
            data-busy={index === turns.length - 1 && busy}
            aria-label={t("conversation.turnLabel", {
              index: index + 1,
              summary: summaries[index],
            })}
            aria-current={active === index ? "true" : "false"}
            onPointerEnter={(e) => {
              const button = e.currentTarget;
              setCenter(
                button.offsetTop +
                  button.offsetHeight / 2 -
                  (button.parentElement?.scrollTop ?? 0),
              );
              setHovered(index);
            }}
            onClick={(e) => {
              e.stopPropagation();
              onNavigate(index);
            }}
          >
            <span className="turn-navigator-dot" />
          </button>
        ))}
      </div>
      {hovered != null && turns[hovered] && (
        <div
          className="turn-navigator-tooltip"
          style={{ "--turn-preview-center": `${center}px` } as CSSProperties}
        >
          <div className="turn-tooltip-header">
            <span className="turn-tooltip-tag">
              {t("conversation.turnN", { n: hovered + 1 })}
            </span>
          </div>
          <div className="turn-tooltip-summary">{summaries[hovered]}</div>
        </div>
      )}
    </nav>
  );
}
