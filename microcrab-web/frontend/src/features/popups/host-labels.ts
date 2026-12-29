import { t } from "../../i18n";

const hostStatusKeys = new Set<string>([
  "detached",
  "connecting",
  "pairing",
  "reconciling",
  "unready",
  "ready",
  "suspended",
  "binding_mismatch",
  "host_preflight_unsupported",
]);

/** Localized lazily so a live locale switch re-renders with the active dictionary. */
export const hostStatus: Record<string, string> = new Proxy(
  {} as Record<string, string>,
  {
    get: (_, k) =>
      typeof k === "string" && hostStatusKeys.has(k)
        ? t(`host.status.${k}`)
        : undefined,
    has: (_, k) => typeof k === "string" && hostStatusKeys.has(k),
  },
);

/** Labels include catalog readiness while the underlying Host transport remains connected. */
export function hostStatusLabel(status: string): string {
  const labels: Record<string, string> = {
    loading_catalog: t("host.readiness.loading"),
    catalog_error: t("host.readiness.catalogError"),
    project_mismatch: t("host.readiness.projectMismatch"),
  };
  return labels[status] ?? hostStatus[status] ?? hostStatus.detached;
}

const hostReasonKeys = new Set<string>([
  "loading_catalog",
  "pairing_expired",
  "host_pairing_expired",
  "pairing_rejected",
  "resume_rejected",
  "bridge_upgrade_required",
  "pairing_required",
  "handshake_timeout",
  "workspace_conflict",
  "workspace_mismatch",
  "directory_not_allowed",
  "host_reconciliation_required",
  "binding_mismatch",
  "host_preflight_unsupported",
  "disconnected",
  "connection_failed",
  "connection_timeout",
  "timed_out",
]);
// Current bridges report pairing_denied; older records use pairing_rejected.
// Both identify the same rejected one-use code and share its existing copy.
hostReasonKeys.add("pairing_denied");

/** Localized lazily so a live locale switch re-renders with the active dictionary. */
export const hostReason: Record<string, string> = new Proxy(
  {} as Record<string, string>,
  {
    get: (_, k) =>
      typeof k === "string" && hostReasonKeys.has(k)
        ? t(`host.reason.${k === "host_pairing_expired" ? "pairing_expired" : k}`)
        : undefined,
    has: (_, k) => typeof k === "string" && hostReasonKeys.has(k),
  },
);
