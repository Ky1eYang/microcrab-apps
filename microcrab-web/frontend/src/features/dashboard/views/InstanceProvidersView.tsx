import { useCallback, useEffect, useId, useRef, useState, type FormEvent } from "react";
import {
  fetchInstanceProviders,
  restoreInstanceProvider,
  retireInstanceProvider,
  setDefaultInstanceProvider,
  testInstanceProvider,
  upsertInstanceProvider,
  type InstanceProviderDto,
} from "../../../client/instance";
import { t } from "../../../i18n";

export function InstanceProvidersView({
  apiBase,
  refreshSignal = 0,
  onUnauthorized,
}: {
  apiBase: string;
  refreshSignal?: number;
  onUnauthorized?: () => void;
}) {
  const formId = useId();
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [items, setItems] = useState<InstanceProviderDto[]>([]);
  const [hasDefault, setHasDefault] = useState(false);
  const [hasCatalog, setHasCatalog] = useState(false);

  const [editingId, setEditingId] = useState<string | null>(null);
  const [editingRev, setEditingRev] = useState(0);
  const [editingEndpoint, setEditingEndpoint] = useState<string | null>(null);
  const [editingHasKey, setEditingHasKey] = useState(false);
  const [editingHeaderNames, setEditingHeaderNames] = useState<string[]>([]);
  const [editingMaxRequestBytes, setEditingMaxRequestBytes] = useState<
    number | null
  >(null);
  const [editingGoogleMedia, setEditingGoogleMedia] = useState(false);

  const [providerId, setProviderId] = useState("");
  const [protocol, setProtocol] = useState("openai-compatible");
  const [auth, setAuth] = useState("bearer");
  const [endpoint, setEndpoint] = useState("");
  const [model, setModel] = useState("");
  const [timeoutMs, setTimeoutMs] = useState("60000");
  const [isDefaultChoice, setIsDefaultChoice] = useState<boolean | null>(null);
  const [apiKeyMode, setApiKeyMode] = useState<"unchanged" | "replace" | "remove">(
    "remove",
  );
  const effectiveIsDefault =
    isDefaultChoice ?? (editingId === null && hasCatalog && !hasDefault);
  const apiKeyRef = useRef<HTMLInputElement>(null);

  const requestSeqRef = useRef(0);
  const mutationSeqRef = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);

  const clearSecretInput = useCallback(() => {
    if (apiKeyRef.current) apiKeyRef.current.value = "";
  }, []);

  const clearEditorFields = useCallback(() => {
    clearSecretInput();
    setEditingId(null);
    setEditingRev(0);
    setEditingEndpoint(null);
    setEditingHasKey(false);
    setEditingHeaderNames([]);
    setEditingMaxRequestBytes(null);
    setEditingGoogleMedia(false);
    setProviderId("");
    setProtocol("openai-compatible");
    setAuth("bearer");
    setEndpoint("");
    setModel("");
    setTimeoutMs("60000");
    setIsDefaultChoice(null);
    setApiKeyMode("remove");
  }, [clearSecretInput]);

  const clearPrivilegedState = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    requestSeqRef.current += 1;
    setLoading(false);
    setHasCatalog(false);
    clearEditorFields();
    setItems([]);
    setHasDefault(false);
    setNotice("");
  }, [clearEditorFields]);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++requestSeqRef.current;
    setLoading(true);
    setError("");
    try {
      const res = await fetchInstanceProviders(apiBase, controller.signal);
      if (controller.signal.aborted || seq !== requestSeqRef.current) return;
      if (!res.ok) {
        clearPrivilegedState();
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setItems(res.data.items);
      setHasDefault(res.data.has_default);
      setHasCatalog(true);
    } catch {
      if (controller.signal.aborted || seq !== requestSeqRef.current) return;
      setError(t("instance.error.loadFailed"));
    } finally {
      if (seq === requestSeqRef.current) setLoading(false);
    }
  }, [apiBase, clearPrivilegedState, onUnauthorized]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      mutationSeqRef.current += 1;
      clearPrivilegedState();
    };
  }, [clearPrivilegedState]);

  useEffect(() => {
    void load();
    return () => {
      abortRef.current?.abort();
    };
  }, [load, refreshSignal]);

  const startEdit = (item: InstanceProviderDto) => {
    clearSecretInput();
    setEditingId(item.provider_id);
    setEditingRev(item.revision);
    setEditingEndpoint(item.endpoint);
    setEditingHasKey(item.has_api_key);
    setEditingHeaderNames(item.header_names);
    setEditingMaxRequestBytes(item.max_request_bytes);
    setEditingGoogleMedia(item.google_function_response_media);
    setProviderId(item.provider_id);
    setProtocol(item.protocol);
    setAuth(item.auth);
    setEndpoint(item.endpoint);
    setModel(item.model);
    setTimeoutMs(String(item.timeout_ms));
    setIsDefaultChoice(item.is_default);
    setApiKeyMode("unchanged");
    setNotice("");
    setError("");
  };

  const endpointChanged =
    editingId !== null &&
    editingHasKey &&
    editingEndpoint !== null &&
    endpoint.trim() !== editingEndpoint;

  const parseTimeoutMs = (): number | null => {
    const trimmed = timeoutMs.trim();
    if (!/^\d+$/.test(trimmed)) return null;
    const n = Number.parseInt(trimmed, 10);
    return Number.isSafeInteger(n) && n > 0 ? n : null;
  };

  const buildSpec = (parsedTimeout: number) => ({
    protocol,
    auth,
    endpoint: endpoint.trim(),
    model: model.trim(),
    timeout_ms: parsedTimeout,
    ...(editingId !== null
      ? {
          max_request_bytes: editingMaxRequestBytes,
          google_function_response_media:
            protocol === "google" ? editingGoogleMedia : false,
        }
      : {}),
  });

  const handleTest = async () => {
    const parsedTimeout = parseTimeoutMs();
    if (parsedTimeout === null) {
      setError(t("instance.providers.invalidTimeout"));
      return;
    }
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setNotice("");
    setBusy(true);
    const key = apiKeyRef.current?.value ?? "";
    if (apiKeyRef.current) apiKeyRef.current.value = "";
    try {
      const res = await testInstanceProvider(apiBase, {
        provider_id: providerId.trim(),
        spec: buildSpec(parsedTimeout),
        api_key_mode: apiKeyMode,
        ...(apiKeyMode === "replace" && key ? { api_key: key } : {}),
      });
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          clearPrivilegedState();
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setNotice(t("instance.providers.testPassed"));
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  const handleSave = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const parsedTimeout = parseTimeoutMs();
    if (parsedTimeout === null) {
      setError(t("instance.providers.invalidTimeout"));
      return;
    }
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setNotice("");
    setBusy(true);
    const key = apiKeyRef.current?.value ?? "";
    if (apiKeyRef.current) apiKeyRef.current.value = "";
    try {
      const res = await upsertInstanceProvider(apiBase, {
        operation_id: crypto.randomUUID(),
        provider_id: providerId.trim(),
        expected_revision: editingId ? editingRev : 0,
        spec: buildSpec(parsedTimeout),
        ...(editingId && editingHeaderNames.length > 0 ? { preserve_headers: true } : {}),
        api_key_mode: apiKeyMode,
        ...(apiKeyMode === "replace" && key ? { api_key: key } : {}),
        is_default: effectiveIsDefault,
      });
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          clearPrivilegedState();
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setNotice(t("instance.providers.saved"));
      clearEditorFields();
      await load();
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  const runAction = async (
    kind: "default" | "retire" | "restore",
    item: InstanceProviderDto,
  ) => {
    let allowClearDefault = false;
    if (kind === "retire" && item.is_default) {
      if (!window.confirm(t("instance.providers.confirmRetireDefault", { id: item.provider_id }))) {
        return;
      }
      allowClearDefault = true;
    }
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setNotice("");
    setBusy(true);
    try {
      const payload = {
        operation_id: crypto.randomUUID(),
        expected_revision: item.revision,
        ...(kind === "retire" && allowClearDefault ? { allow_clear_default: true } : {}),
      };
      const res =
        kind === "default"
          ? await setDefaultInstanceProvider(apiBase, item.provider_id, payload)
          : kind === "retire"
            ? await retireInstanceProvider(apiBase, item.provider_id, payload)
            : await restoreInstanceProvider(apiBase, item.provider_id, payload);
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          clearPrivilegedState();
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setNotice(t("instance.providers.updated"));
      await load();
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  return (
    <div className="sb-view-container" data-testid="instance-providers-view">
      {loading && items.length === 0 ? (
        <div className="sb-card p-6 text-xs text-neutral-400" role="status">
          {t("instance.loading")}
        </div>
      ) : null}
      {error ? (
        <p className="inline-notice" role="alert" data-tone="danger">
          {error}
        </p>
      ) : null}
      {notice ? (
        <p className="inline-notice" role="status">
          {notice}
        </p>
      ) : null}

      <section className="sb-card p-4" aria-labelledby={`${formId}-list`}>
        <h2 id={`${formId}-list`} className="text-sm font-semibold">
          {t("instance.providers.listTitle")}
        </h2>
        {items.length === 0 ? (
          <p className="setup-help">{t("instance.providers.empty")}</p>
        ) : (
          <div className="setup-form">
            {items.map((item) => (
              <div key={item.provider_id} className="setup-field">
                <div>
                  <strong className="monospace-text">{item.provider_id}</strong>{" "}
                  <span>
                    ({item.status}
                    {item.is_default ? ` · ${t("instance.providers.defaultBadge")}` : ""})
                  </span>
                </div>
                <div className="setup-help monospace-text">
                  {item.protocol} · {item.model} · {item.endpoint} ·{" "}
                  {item.has_api_key
                    ? t("instance.providers.keyStored")
                    : t("instance.providers.noKey")}
                </div>
                <div className="auth-actions">
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={busy}
                    onClick={() => startEdit(item)}
                  >
                    {t("instance.providers.edit")}
                  </button>
                  {item.status === "active" && !item.is_default ? (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={busy}
                      onClick={() => void runAction("default", item)}
                    >
                      {t("instance.providers.setDefault")}
                    </button>
                  ) : null}
                  {item.status === "active" ? (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={busy}
                      onClick={() => void runAction("retire", item)}
                    >
                      {t("instance.providers.retire")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={busy}
                      onClick={() => void runAction("restore", item)}
                    >
                      {t("instance.providers.restore")}
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>
        )}
      </section>

      <section className="sb-card p-4" aria-labelledby={`${formId}-form`}>
        <h2 id={`${formId}-form`} className="text-sm font-semibold">
          {editingId
            ? t("instance.providers.editTitle", { id: editingId })
            : t("instance.providers.createTitle")}
        </h2>
        {endpointChanged && apiKeyMode === "unchanged" ? (
          <p className="inline-notice" role="alert" data-tone="warn">
            {t("instance.providers.endpointSecretWarning")}
          </p>
        ) : null}
        {editingHeaderNames.length > 0 ? (
          <p className="inline-notice" role="note">
            {t("instance.providers.headersPreserved", {
              names: editingHeaderNames.join(", "),
            })}
          </p>
        ) : null}
        <form method="post" className="setup-form" onSubmit={handleSave}>
          <div className="setup-field">
            <label htmlFor={`${formId}-pid`}>{t("setup.provider.id")}</label>
            <input
              id={`${formId}-pid`}
              type="text"
              value={providerId}
              disabled={editingId !== null}
              onChange={(e) => setProviderId(e.target.value)}
              required
            />
          </div>
          <div className="setup-field">
            <label htmlFor={`${formId}-proto`}>{t("setup.provider.protocol")}</label>
            <select
              id={`${formId}-proto`}
              value={protocol}
              onChange={(e) => setProtocol(e.target.value)}
            >
              <option value="openai-compatible">openai-compatible</option>
              <option value="openai">openai</option>
              <option value="openai-responses">openai-responses</option>
              <option value="anthropic">anthropic</option>
              <option value="google">google</option>
              <option value="systemone">systemone</option>
              <option value="openai-decision">openai-decision</option>
              <option value="google-decision">google-decision</option>
            </select>
          </div>
          <div className="setup-field">
            <label htmlFor={`${formId}-auth`}>{t("setup.provider.auth")}</label>
            <select
              id={`${formId}-auth`}
              value={auth}
              onChange={(e) => setAuth(e.target.value)}
            >
              <option value="bearer">bearer</option>
              <option value="native">native</option>
            </select>
          </div>
          <div className="setup-field">
            <label htmlFor={`${formId}-ep`}>{t("setup.provider.endpoint")}</label>
            <input
              id={`${formId}-ep`}
              type="url"
              value={endpoint}
              onChange={(e) => setEndpoint(e.target.value)}
              required
            />
          </div>
          <div className="setup-field">
            <label htmlFor={`${formId}-model`}>{t("setup.provider.model")}</label>
            <input
              id={`${formId}-model`}
              type="text"
              value={model}
              onChange={(e) => setModel(e.target.value)}
              required
            />
          </div>
          <div className="setup-field">
            <label htmlFor={`${formId}-timeout`}>{t("instance.providers.timeoutMs")}</label>
            <input
              id={`${formId}-timeout`}
              type="text"
              inputMode="numeric"
              value={timeoutMs}
              onChange={(e) => setTimeoutMs(e.target.value)}
            />
          </div>
          <fieldset className="setup-fieldset">
            <legend>{t("setup.provider.apiKey")}</legend>
            {(["unchanged", "replace", "remove"] as const)
              .filter((m) => editingId !== null || m !== "unchanged")
              .map((mode) => (
                <label key={mode} className="setup-radio-row">
                  <input
                    type="radio"
                    name="provider_api_key_mode"
                    checked={apiKeyMode === mode}
                    onChange={() => {
                      clearSecretInput();
                      setApiKeyMode(mode);
                    }}
                  />
                  <span>
                    {editingId === null && mode === "remove"
                      ? t("instance.providers.keyMode.none")
                      : t(`instance.providers.keyMode.${mode}`)}
                  </span>
                </label>
              ))}
            {apiKeyMode === "replace" ? (
              <div className="setup-field">
                <label htmlFor={`${formId}-key`}>{t("setup.provider.apiKey")}</label>
                <input
                  ref={apiKeyRef}
                  id={`${formId}-key`}
                  type="password"
                  autoComplete="off"
                />
              </div>
            ) : null}
          </fieldset>
          <label className="setup-radio-row">
            <input
              type="checkbox"
              checked={effectiveIsDefault}
              onChange={(e) => setIsDefaultChoice(e.target.checked)}
            />
            <span>{t("instance.providers.markDefault")}</span>
          </label>
          <div className="auth-actions">
            <button
              type="button"
              className="ghost-btn"
              disabled={busy}
              onClick={() => void handleTest()}
            >
              {t("instance.providers.test")}
            </button>
            <button type="submit" className="primary-btn" disabled={busy}>
              {t("instance.providers.save")}
            </button>
            {editingId ? (
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={clearEditorFields}
              >
                {t("instance.providers.cancelEdit")}
              </button>
            ) : null}
          </div>
        </form>
      </section>
    </div>
  );
}
