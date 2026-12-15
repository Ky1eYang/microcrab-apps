import { t } from "../../i18n";

export type ProjectSettingsSection =
  "agents" | "models" | "prompts" | "permissions";

export type ProjectSettingsView = {
  section: ProjectSettingsSection | null;
  onSectionChange: (section: ProjectSettingsSection) => void;
};

export const errorText = (error: unknown) =>
  error instanceof Error ? error.message : String(error);
export const byteHint = (bytes: number) => {
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let value = bytes,
    unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return t("settingsUX.byteHint", {
    value: `${Number(value.toFixed(2))} ${units[unit]}`,
  });
};

/** Local validation routes concrete protocol paths to the actual editable control. */
export function clearFailure(root: HTMLElement | null) {
  root?.querySelectorAll("[aria-invalid]").forEach((node) => {
    node.removeAttribute("aria-invalid");
    node.removeAttribute("aria-errormessage");
  });
  root
    ?.querySelectorAll(".settings-field-error")
    .forEach((node) => node.remove());
}
export function focusFailure(root: HTMLElement | null, path: string, message: string) {
  if (!root) return;
  clearFailure(root);
  const controls = [
    ...root.querySelectorAll<
      HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement
    >("[data-validation-path]"),
  ];
  const control =
    controls.find((node) => node.dataset.validationPath === path) ??
    controls.find(
      (node) =>
        path.startsWith(node.dataset.validationPath + ".") ||
        path.startsWith(node.dataset.validationPath + "["),
    );
  if (!control) return;
  const detail = document.createElement("p");
  detail.className = "settings-field-error";
  detail.id = `${root.dataset.testid}-field-error`;
  detail.textContent = message;
  detail.setAttribute("role", "alert");
  control.setAttribute("aria-invalid", "true");
  control.setAttribute("aria-errormessage", detail.id);
  control.insertAdjacentElement("afterend", detail);
  control.focus({ preventScroll: true });
  control.scrollIntoView({ block: "center", behavior: "instant" });
}
export const failurePath = (failure: unknown) => {
  const path = errorText(failure).split(":")[0];
  return path === "settings.auto_compaction"
    ? "settings.auto_compaction.turn_threshold"
    : path;
};

