/**
 * Extensible `@` mention provider registry for the Composer.
 * Each provider returns grouped items filtered by the active `@<query>`.
 * Secret Vars are registered as the first provider; future providers (files,
 * references, subagents, etc.) plug into `MENTION_PROVIDERS` without changing
 * the menu shell or composer keyboard wiring.
 */
import { formatComposerSecretToken } from "../../client/composer-secret-tokens";
import { listSecretMentionOptions } from "../../client/session-vault";
import { t } from "../../i18n";

export interface MentionContext {
  ownerId: string | undefined;
  sessionId: string | null | undefined;
}

export type MentionAction =
  | { kind: "insert"; text: string }
  | { kind: "open_secret_create" };

export interface MentionItem {
  id: string;
  optionId: string;
  testId?: string;
  icon: string;
  title: string;
  description: string;
  keywords?: readonly string[];
  action: MentionAction;
}

export interface MentionGroup {
  id: string;
  label: string;
  items: MentionItem[];
}

export interface MentionProvider {
  id: string;
  getGroup: (ctx: MentionContext, query: string) => MentionGroup | null;
}

function matchesQuery(
  query: string,
  title: string,
  description: string,
  keywords?: readonly string[],
): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  if (title.toLowerCase().includes(q)) return true;
  if (description.toLowerCase().includes(q)) return true;
  if (keywords?.some((kw) => kw.toLowerCase().includes(q))) return true;
  return false;
}

export const secretMentionProvider: MentionProvider = {
  id: "secret",
  getGroup(ctx, query) {
    const items: MentionItem[] = [];
    const createTitle = t("composer.secret.createOption");
    const createDesc = t("composer.secret.createDescription");
    if (
      matchesQuery(query, createTitle, createDesc, [
        "secret",
        "vault",
        "key",
        "token",
        "password",
        "var",
      ])
    ) {
      items.push({
        id: "secret:create",
        optionId: "composer-mention-secret-create",
        testId: "composer-secret-new-option",
        icon: "plus",
        title: createTitle,
        description: createDesc,
        action: { kind: "open_secret_create" },
      });
    }
    const options = listSecretMentionOptions(ctx.ownerId, ctx.sessionId);
    for (const opt of options) {
      const title = opt.label ?? opt.surrogate;
      const desc =
        (opt.label ? `${opt.surrogate} · ` : "") +
        (opt.pending
          ? t("composer.secret.pendingHint")
          : t("composer.secret.bytesHint", { count: opt.rawBytes }));
      if (!matchesQuery(query, title, desc, [opt.surrogate, opt.kind])) continue;
      items.push({
        id: `secret:item:${opt.surrogate}`,
        optionId: `composer-mention-secret-${opt.surrogate}`,
        icon: "key",
        title,
        description: desc,
        action: {
          kind: "insert",
          text: `${formatComposerSecretToken(opt.surrogate, opt.label, options)} `,
        },
      });
    }
    if (items.length === 0) return null;
    return {
      id: "secret",
      label: t("composer.mention.group.secret"),
      items,
    };
  },
};

export const MENTION_PROVIDERS: readonly MentionProvider[] = [
  secretMentionProvider,
];

export function resolveMentionGroups(
  ctx: MentionContext,
  query: string,
  providers: readonly MentionProvider[] = MENTION_PROVIDERS,
): MentionGroup[] {
  const groups: MentionGroup[] = [];
  for (const provider of providers) {
    const group = provider.getGroup(ctx, query);
    if (group && group.items.length > 0) groups.push(group);
  }
  return groups;
}

export function flattenMentionGroups(groups: readonly MentionGroup[]): MentionItem[] {
  const flat: MentionItem[] = [];
  for (const group of groups) {
    for (const item of group.items) flat.push(item);
  }
  return flat;
}
