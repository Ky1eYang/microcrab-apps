import { t, type ResolvedLocale } from "../../i18n";
import type { ToolPermissionDisplay } from "./tool-permission";

const permissionTone: Record<
  ToolPermissionDisplay,
  "allow" | "ask" | "deny" | "neutral"
> = {
  allow: "allow",
  ask: "ask",
  deny: "deny",
  conditional: "neutral",
  combined: "neutral",
  unregistered: "neutral",
  loading: "neutral",
  unavailable: "neutral",
};

function permissionLabel(locale: ResolvedLocale) {
  return (status: ToolPermissionDisplay) => {
    const label = t(`promptViewer.perm.${status}.label`, undefined, locale);
    const explanation = t(
      `promptViewer.perm.${status}.desc`,
      undefined,
      locale,
    );
    const scope = t("promptViewer.permissionScope", undefined, locale);
    return {
      label,
      explanation: `${scope}: ${explanation}`,
      tone: permissionTone[status],
    };
  };
}

export function promptLabels(locale: ResolvedLocale) {
  return {
    title: t("promptViewer.title", undefined, locale),
    system: t("promptViewer.system", undefined, locale),
    emptySystem: t("promptViewer.emptySystem", undefined, locale),
    tools: t("promptViewer.tools", undefined, locale),
    noTools: t("promptViewer.noTools", undefined, locale),
    declarationsOnly: t("promptViewer.declarationsOnly", undefined, locale),
    refreshPermissions: t(
      "promptViewer.refreshPermissions",
      undefined,
      locale,
    ),
    permission: permissionLabel(locale),
    parameters: t("promptViewer.parameters", undefined, locale),
    rawSource: t("promptViewer.rawSource", undefined, locale),
    parameterFields: t("promptViewer.parameterFields", undefined, locale),
    required: t("promptViewer.required", undefined, locale),
    noDescription: t("promptViewer.noDescription", undefined, locale),
    noParameterFields: t("promptViewer.noParameterFields", undefined, locale),
    parameterScope: t("promptViewer.parameterScope", undefined, locale),
    parameterLimit: t("promptViewer.parameterLimit", undefined, locale),
    loading: t("promptViewer.loading", undefined, locale),
    forbidden: t("promptViewer.forbidden", undefined, locale),
    outOfScope: t("promptViewer.outOfScope", undefined, locale),
    unavailable: t("promptViewer.unavailable", undefined, locale),
    stale: t("promptViewer.stale", undefined, locale),
    responseLimit: t("promptViewer.responseLimit", undefined, locale),
    failed: t("promptViewer.failed", undefined, locale),
    retry: t("promptViewer.retry", undefined, locale),
    previous: t("promptViewer.previous", undefined, locale),
    next: t("promptViewer.next", undefined, locale),
  };
}

export type PromptLabels = ReturnType<typeof promptLabels>;
