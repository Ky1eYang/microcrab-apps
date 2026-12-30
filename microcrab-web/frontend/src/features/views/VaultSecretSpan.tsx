import { memo, useState, useSyncExternalStore } from "react";
import {
  getSessionVaultRevision,
  resolveSecretToken,
  subscribeSessionVault,
} from "../../client/session-vault";
import { t } from "../../i18n";
import { useAppSelector } from "../../state";
import { Icon } from "../shared";

export const VaultSecretSpan = memo(function VaultSecretSpan({
  token,
  label,
}: {
  token: string;
  label?: string;
}) {
  useSyncExternalStore(
    subscribeSessionVault,
    getSessionVaultRevision,
    getSessionVaultRevision,
  );
  const ownerId = useAppSelector((state) =>
    state.authSession?.authenticated
      ? state.authSession.principal?.owner
      : undefined,
  );
  const sessionId = useAppSelector((state) => state.sessionId ?? undefined);
  const resolved = resolveSecretToken(token, ownerId, sessionId);
  const revealScope = resolved.canReveal
    ? `${ownerId ?? ""}\0${sessionId ?? ""}\0${token}`
    : null;
  const [revealedFor, setRevealedFor] = useState<string | null>(null);
  if (revealedFor !== null && revealedFor !== revealScope) {
    setRevealedFor(null);
  }
  const showReal =
    revealScope !== null &&
    revealedFor === revealScope &&
    resolved.rawText !== undefined;
  const distinctLabel = (() => {
    const candidate = label?.trim() || resolved.label?.trim();
    if (!candidate) return undefined;
    if (candidate === resolved.surrogate || candidate === token) return undefined;
    return candidate;
  })();

  const displayedValue = showReal ? resolved.rawText : resolved.surrogate;
  const title = showReal
    ? t("vaultSecret.showingReal", { token: resolved.surrogate })
    : resolved.canReveal
      ? t("vaultSecret.showingFake", { token: resolved.surrogate })
      : t("vaultSecret.unavailable");

  return (
    <span
      className="vault-secret-span"
      data-vault-secret={resolved.surrogate}
      data-revealed={showReal ? "true" : "false"}
      title={title}
    >
      {distinctLabel && (
        <span className="vault-secret-label">{distinctLabel}</span>
      )}
      <span className="vault-secret-value">{displayedValue}</span>
      <button
        type="button"
        className="vault-secret-eye-btn"
        aria-label={
          showReal
            ? t("vaultSecret.hide")
            : resolved.canReveal
              ? t("vaultSecret.reveal")
              : t("vaultSecret.unavailable")
        }
        title={
          showReal
            ? t("vaultSecret.hide")
            : resolved.canReveal
              ? t("vaultSecret.reveal")
              : t("vaultSecret.unavailable")
        }
        aria-pressed={showReal}
        disabled={!resolved.canReveal}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          if (revealScope !== null) {
            setRevealedFor((prev) => (prev === revealScope ? null : revealScope));
          }
        }}
      >
        <Icon name={showReal ? "eye-off" : "eye"} size={12} />
      </button>
    </span>
  );
});
