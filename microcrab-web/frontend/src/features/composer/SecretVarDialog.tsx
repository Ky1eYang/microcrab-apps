import { useEffect, useRef, useState } from "react";
import {
  listSecretMentionOptions,
  registerPendingSecret,
  resolveSecretToken,
  updatePendingSecret,
} from "../../client/session-vault";
import { formatComposerSecretToken } from "../../client/composer-secret-tokens";
import { validateSecretLabel } from "../../client/vault-cipher-box";
import { t } from "../../i18n";
import { ContentDialog } from "../ContentDialog";
import { Icon } from "../shared";

export interface SecretVarDialogEditing {
  surrogate: string;
  label?: string;
  pending: boolean;
}

export function SecretVarDialog({
  ownerId,
  sessionId,
  editing,
  onSave,
  onClose,
}: {
  ownerId: string | undefined;
  sessionId: string | null | undefined;
  editing?: SecretVarDialogEditing;
  onSave: (tokenText: string) => void;
  onClose: () => void;
}) {
  const [label, setLabel] = useState(editing?.label ?? "");
  const [showSecret, setShowSecret] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const labelInputRef = useRef<HTMLInputElement>(null);
  const secretInputRef = useRef<HTMLInputElement>(null);
  const canKeepValue = Boolean(editing?.pending);
  const mountInitRef = useRef({
    surrogate: editing?.surrogate,
    ownerId,
    sessionId,
  });

  useEffect(() => {
    const input = secretInputRef.current;
    if (!input) return;
    const init = mountInitRef.current;
    if (init.surrogate) {
      const resolved = resolveSecretToken(
        init.surrogate,
        init.ownerId,
        init.sessionId ?? undefined,
      );
      if (resolved.canReveal && resolved.rawText) {
        input.value = resolved.rawText;
      }
    }
    input.focus();
    return () => {
      input.value = "";
    };
  }, []);

  const clearAndClose = () => {
    if (secretInputRef.current) secretInputRef.current.value = "";
    onClose();
  };

  const handleSubmit = () => {
    const rawValue = secretInputRef.current?.value ?? "";
    if (!rawValue && !canKeepValue) {
      setError(t("composer.secret.valueRequired"));
      secretInputRef.current?.focus();
      return;
    }
    let cleanLabel: string | undefined;
    try {
      cleanLabel = validateSecretLabel(label) ?? undefined;
    } catch (err) {
      setError(
        err instanceof Error ? err.message : t("composer.secret.invalidLabel"),
      );
      labelInputRef.current?.focus();
      return;
    }
    try {
      const result = editing
        ? updatePendingSecret({
            ownerId,
            sessionId,
            surrogate: editing.surrogate,
            label: cleanLabel,
            rawText: rawValue ? rawValue : undefined,
          })
        : registerPendingSecret({
            ownerId,
            sessionId,
            label: cleanLabel,
            rawText: rawValue,
          });
      if (secretInputRef.current) secretInputRef.current.value = "";
      setError(null);
      const options = listSecretMentionOptions(ownerId, sessionId);
      const token = formatComposerSecretToken(
        result.surrogate,
        result.label,
        options,
      );
      onSave(editing ? token : `${token} `);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : t("composer.secret.createFailed"),
      );
    }
  };

  return (
    <ContentDialog
      title={t(editing ? "composer.secret.editTitle" : "composer.secret.createTitle")}
      onClose={clearAndClose}
    >
      <form
        className="composer-secret-dialog-form"
        data-testid="composer-secret-dialog"
        onSubmit={(event) => {
          event.preventDefault();
          handleSubmit();
        }}
      >
        <p className="inline-notice composer-secret-dialog-notice" data-tone="neutral">
          <Icon name="key" size={14} aria-hidden="true" />
          <span>{t("composer.secret.localPrivacyHint")}</span>
        </p>
        <label className="composer-secret-field">
          <span>{t("composer.secret.labelOptional")}</span>
          <input
            ref={labelInputRef}
            type="text"
            className="settings-input"
            maxLength={64}
            autoComplete="off"
            spellCheck={false}
            placeholder={t("composer.secret.labelPlaceholder")}
            value={label}
            onChange={(event) => {
              setLabel(event.target.value);
              if (error) setError(null);
            }}
          />
        </label>
        <label className="composer-secret-field">
          <span>{t("composer.secret.valueLabel")}</span>
          <div className="composer-secret-input-row">
            <input
              ref={secretInputRef}
              type={showSecret ? "text" : "password"}
              className="settings-input"
              autoComplete="new-password"
              spellCheck={false}
              placeholder={t(
                canKeepValue
                  ? "composer.secret.editKeepValuePlaceholder"
                  : "composer.secret.valuePlaceholder",
              )}
              onChange={() => {
                if (error) setError(null);
              }}
            />
            <button
              type="button"
              className="action-icon-btn composer-secret-eye-toggle"
              aria-label={t(showSecret ? "vaultSecret.hide" : "vaultSecret.reveal")}
              title={t(showSecret ? "vaultSecret.hide" : "vaultSecret.reveal")}
              aria-pressed={showSecret}
              onClick={() => setShowSecret((prev) => !prev)}
            >
              <Icon name={showSecret ? "eye-off" : "eye"} size={14} />
            </button>
          </div>
        </label>
        {error && (
          <div className="composer-secret-error" role="alert">
            {error}
          </div>
        )}
        <div className="composer-secret-form-actions">
          <button
            type="button"
            className="ghost-btn"
            onClick={clearAndClose}
          >
            {t("composer.secret.cancel")}
          </button>
          <button
            type="submit"
            className="dropdown-apply-btn"
            data-testid="composer-secret-submit"
          >
            {t(editing ? "composer.secret.save" : "composer.secret.insert")}
          </button>
        </div>
      </form>
    </ContentDialog>
  );
}
