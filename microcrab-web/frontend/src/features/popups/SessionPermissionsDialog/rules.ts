import type {
  NativeModelSelection,
  PolicySnapshot,
  SessionPermissionConfig,
} from "../../../client/types";

import {
  isRecord,
  simpleToolRule,
  type ToolAction,
  validatePermissionConfig,
} from "../../../client/permissions";
export {
  isRecord,
  setSimpleToolRule,
  simpleToolRule,
  type ToolAction,
} from "../../../client/permissions";

export function simpleAction(
  config: SessionPermissionConfig,
  agent: string,
  mode: string,
  tool: string,
): ToolAction | "" {
  const rule = config.overrides
    .filter((row) => simpleToolRule(row, agent, mode, tool))
    .at(-1);
  return isRecord(rule) ? (rule.action as ToolAction) : "";
}
export function resetSimpleRules(
  config: SessionPermissionConfig,
  inventory: PolicySnapshot["tool_inventory"],
): SessionPermissionConfig {
  if (!inventory) return config;
  return {
    ...config,
    overrides: config.overrides.filter(
      (row) =>
        !inventory.modes.some((mode) =>
          mode.tools.some((tool) =>
            simpleToolRule(row, inventory.agent, mode.name, tool.name),
          ),
        ),
    ),
  };
}
export function modelKey(
  selection: NativeModelSelection | null | undefined,
): string {
  return selection
    ? JSON.stringify([
        selection.provider_id,
        selection.model,
        selection.variant ?? null,
      ])
    : "";
}
export function parsePermissionDraft(text: string): SessionPermissionConfig {
  const value: unknown = JSON.parse(text);
  validatePermissionConfig(value);
  return { ...value, initialization: value.initialization ?? "allow" };
}
