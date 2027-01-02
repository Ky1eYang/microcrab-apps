import { useEffect, useId, useRef, useState } from "react";
import {
  normalizeBaseUrl,
  probeBackendHealth,
} from "../client/api";
import { diagnosticMessage } from "../client/diagnostics";
import { t } from "../i18n";

type StatusState = {
  kind: "error" | "success" | "info";
  text: string;
} | null;

const PRESET_PORTS = [4096, 4108, 8000] as const;

export function BackendServerControl({
  apiBase,
  mode,
  busy = false,
  onSave,
  onReset,
}: {
  apiBase: string;
  mode: "settings" | "login";
  busy?: boolean;
  onSave: (normalizedBase: string) => Promise<unknown> | void;
  onReset: () => Promise<unknown> | void;
}) {
  const [draft, setDraft] = useState(apiBase);
  const [dirty, setDirty] = useState(false);
  const [status, setStatus] = useState<StatusState>(null);
  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);
  const probeAbort = useRef<AbortController | null>(null);
  const probeTicket = useRef(0);
  const alive = useRef(true);
  const latestApiBase = useRef(apiBase);
  latestApiBase.current = apiBase;
  const hintId = useId();
  const statusId = useId();
  const inputId = mode === "login" ? "login-backend-url" : "api-url";

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      probeAbort.current?.abort();
    };
  }, []);

  useEffect(() => {
    setDraft(apiBase);
    setDirty(false);
  }, [apiBase]);

  const cancelProbe = () => {
    probeTicket.current++;
    probeAbort.current?.abort();
    probeAbort.current = null;
    if (alive.current) setTesting(false);
  };

  const parseDraft = (): string | null => {
    try {
      return normalizeBaseUrl(draft);
    } catch {
      setStatus({ kind: "error", text: t("backendServer.invalidUrl") });
      return null;
    }
  };

  const handleTest = async () => {
    const normalized = parseDraft();
    if (!normalized) return;
    setDraft(normalized);
    cancelProbe();
    const ticket = ++probeTicket.current;
    const controller = new AbortController();
    probeAbort.current = controller;
    setTesting(true);
    setStatus({ kind: "info", text: t("backendServer.testing") });
    try {
      const result = await probeBackendHealth(normalized, controller.signal);
      if (!alive.current || ticket !== probeTicket.current) return;
      setStatus({
        kind: "success",
        text: t("backendServer.reachable", {
          origin: new URL(result.base).origin,
        }),
      });
    } catch (error) {
      if (!alive.current || ticket !== probeTicket.current) return;
      setStatus({
        kind: "error",
        text: t("backendServer.unreachable", {
          detail: diagnosticMessage(error),
        }),
      });
    } finally {
      if (probeAbort.current === controller) probeAbort.current = null;
      if (alive.current && ticket === probeTicket.current) setTesting(false);
    }
  };

  const handleSave = async () => {
    const normalized = parseDraft();
    if (!normalized) return;
    setDraft(normalized);
    setDirty(false);
    cancelProbe();
    setStatus(null);
    setSaving(true);
    try {
      const applied = await onSave(normalized);
      if (alive.current && applied !== undefined)
        setStatus({
          kind: "success",
          text: t("backendServer.saved", {
            origin: new URL(normalized).origin,
          }),
        });
    } catch (error) {
      if (alive.current)
        setStatus({
          kind: "error",
          text: diagnosticMessage(error) || t("backendServer.invalidUrl"),
        });
    } finally {
      if (alive.current) setSaving(false);
    }
  };

  const handleReset = async () => {
    cancelProbe();
    setStatus(null);
    setSaving(true);
    try {
      const applied = await onReset();
      if (alive.current) {
        const fallback =
          typeof applied === "string" ? applied : latestApiBase.current;
        setDraft(fallback);
        setDirty(false);
        if (applied !== undefined) {
          setStatus({
            kind: "info",
            text: t("backendServer.resetDone", {
              origin: new URL(fallback).origin,
            }),
          });
        }
      }
    } catch (error) {
      if (alive.current)
        setStatus({
          kind: "error",
          text: diagnosticMessage(error),
        });
    } finally {
      if (alive.current) setSaving(false);
    }
  };

  const disabled = busy || saving;
  const describedBy =
    [mode === "settings" ? hintId : "", status ? statusId : ""]
      .filter(Boolean)
      .join(" ") || undefined;

  return (
    <div className="settings-form-group" data-testid="backend-server-control">
      <label className="settings-form-label" htmlFor={inputId}>
        {t("settingsDlg.apiUrl")}
      </label>
      <div className="settings-port-input-row">
        <input
          id={inputId}
          data-testid="backend-url-input"
          className="settings-input"
          type="url"
          inputMode="url"
          spellCheck={false}
          placeholder={t("settingsDlg.apiUrlPlaceholder")}
          value={draft}
          disabled={disabled}
          aria-invalid={status?.kind === "error" || undefined}
          aria-describedby={describedBy}
          onChange={(event) => {
            setDraft(event.target.value);
            setDirty(true);
            setStatus(null);
            cancelProbe();
          }}
          onBlur={() => {
            if (dirty && draft.trim()) void parseDraft();
          }}
        />
        {mode === "settings" ? (
          <div className="preset-buttons">
            {PRESET_PORTS.map((port) => (
              <button
                className="preset-btn"
                type="button"
                key={port}
                disabled={disabled}
                onClick={() => {
                  setDraft(`http://127.0.0.1:${port}/`);
                  setDirty(true);
                  setStatus(null);
                  cancelProbe();
                }}
              >
                {port === 4096 ? t("settingsDlg.defaultPort") : port}
              </button>
            ))}
          </div>
        ) : null}
      </div>
      {mode === "settings" ? (
        <div id={hintId} className="settings-input-hint">
          {t("settingsDlg.sameOrigin")}
        </div>
      ) : null}
      {status ? (
        <div
          id={statusId}
          className="settings-feedback-banner"
          data-tone={status.kind}
          data-testid="backend-status-banner"
          role={status.kind === "error" ? "alert" : "status"}
        >
          {status.text}
        </div>
      ) : null}
      <div className="settings-actions-row">
        <button
          className="ghost-btn"
          data-testid="backend-test-btn"
          type="button"
          disabled={disabled || testing}
          onClick={() => void handleTest()}
        >
          {testing ? t("backendServer.testing") : t("backendServer.test")}
        </button>
        <button
          className="ghost-btn"
          data-testid="backend-reset-btn"
          type="button"
          disabled={disabled}
          onClick={() => void handleReset()}
        >
          {t("settingsDlg.reset")}
        </button>
        <button
          className="primary-btn"
          data-testid="backend-save-btn"
          type="button"
          disabled={disabled}
          onClick={() => void handleSave()}
        >
          {mode === "login"
            ? t("backendServer.applyLogin")
            : t("settingsDlg.save")}
        </button>
      </div>
    </div>
  );
}
