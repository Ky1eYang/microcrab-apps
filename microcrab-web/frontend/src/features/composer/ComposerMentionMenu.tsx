import { t } from "../../i18n";
import { Icon } from "../shared";
import type { MentionGroup, MentionItem } from "./mention-providers";

export function ComposerMentionMenu({
  groups,
  activeItemId,
  onHover,
  onSelect,
}: {
  groups: readonly MentionGroup[];
  activeItemId: string | undefined;
  onHover: (index: number) => void;
  onSelect: (item: MentionItem) => void;
}) {
  let cursor = 0;
  return (
    <div
      className="composer-action-menu composer-mention-menu"
      role="listbox"
      id="composer-mention-palette"
      data-testid="composer-mention-menu"
      aria-label={t("composer.mention.menuTitle")}
      onMouseDown={(event) => event.preventDefault()}
    >
      {groups.length === 0 ? (
        <div className="composer-action-status" role="status">
          {t("composer.mention.noMatches")}
        </div>
      ) : (
        groups.map((group) => (
          <div key={group.id} className="composer-action-section">
            <div className="composer-action-section-label">{group.label}</div>
            {group.items.map((item) => {
              const rowIndex = cursor++;
              const selected = item.id === activeItemId;
              return (
                <button
                  key={item.id}
                  id={item.optionId}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  data-testid={item.testId}
                  className="composer-action-row"
                  onMouseEnter={() => onHover(rowIndex)}
                  onClick={() => onSelect(item)}
                >
                  <span className="composer-action-icon" aria-hidden="true">
                    <Icon name={item.icon} size={14} />
                  </span>
                  <span>
                    <span className="composer-action-title">{item.title}</span>
                  </span>
                  <span className="composer-action-desc">{item.description}</span>
                </button>
              );
            })}
          </div>
        ))
      )}
    </div>
  );
}
