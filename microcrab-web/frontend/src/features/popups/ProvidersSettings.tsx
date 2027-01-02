import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useApp } from "../../state";
import { t } from "../../i18n";
import { CommandError } from "../../client/errors";
import { MODEL_PROTOCOLS } from "../../client/types";
import {
  validateProviderConfig,
  validateModelOverlays,
  type ProviderConfig,
  type PublicProvider,
  type ModelOverlay,
} from "../../client/settings";
import {
  byteHint,
  clearFailure,
  errorText,
  failurePath,
  focusFailure,
} from "./settingsHelpers";

type ProviderDraft = Omit<ProviderConfig, "max_request_bytes"> & {
  max_request_bytes: string;
};

const emptyProvider = (): ProviderDraft => ({
  name: "",
  protocol: "openai-compatible",
  endpoint: "",
  auth: "native",
  timeout_ms: 60000,
  max_request_bytes: "",
  models: [],
});
type HeaderRow = { key: string; value: string };
type DiscoveryFeedback =
  | { phase: "pending" }
  | { phase: "success"; count: number }
  | { phase: "error"; reason: string; outcomeUnknown: boolean };
const toHeaderRows = (headers?: Record<string, string>): HeaderRow[] =>
  Object.entries(headers ?? {}).map(([key, value]) => ({ key, value }));
export function ProvidersSettings() {
  const { state, dispatch } = useApp();
  const owner = JSON.stringify([
    state.apiBase,
    state.authSession?.principal?.owner,
  ]);
  const [providers, setProviders] = useState<PublicProvider[]>([]);
  const [selected, setSelected] = useState<PublicProvider | null>(null);
  const [creatingNew, setCreatingNew] = useState(false);
  const [id, setId] = useState("");
  const [draft, setDraft] = useState<ProviderDraft>(emptyProvider);
  const [headerRows, setHeaderRows] = useState<HeaderRow[]>([]);
  const [keyAction, setKeyAction] = useState("retain");
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const [discovery, setDiscovery] = useState<DiscoveryFeedback | null>(null);
  const [deleteConfirm, setDeleteConfirm] = useState(false);
  const [modelSearch, setModelSearch] = useState("");
  const [modelFilter, setModelFilter] = useState<
    "all" | "enabled" | "overridden"
  >("all");
  const [expandedModelKey, setExpandedModelKey] = useState<string | null>(null);
  const generation = useRef(0);
  const listRequest = useRef(0);
  const editIntent = useRef(0);
  const activeSelection = useRef<{ id: string | null; creating: boolean }>({
    id: null,
    creating: false,
  });
  const busyRef = useRef(false);
  const modelKeys = useRef<string[]>([]);
  const nextModelKey = useRef(0);
  const controlId = useId();
  const [configOpen, setConfigOpen] = useState(true);
  const [pendingFailure, setPendingFailure] = useState<{
    path: string;
    message: string;
  } | null>(null);
  const form = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    if (pendingFailure) {
      focusFailure(form.current, pendingFailure.path, pendingFailure.message);
      setPendingFailure(null);
    }
  }, [pendingFailure]);
  const connectionReadonly = Boolean(
    selected?.read_only || selected?.scope === "admin",
  );
  const requestBytes = draft.max_request_bytes.trim();
  const maxRequestBytes =
    requestBytes === ""
      ? null
      : /^\d+$/.test(requestBytes)
        ? Number(requestBytes)
        : NaN;
  const request = (method: string, params = {}) =>
    dispatch({ type: "SettingsRequest", method, params });
  const edit = (provider: PublicProvider | null, isNew = false) => {
    editIntent.current++;
    activeSelection.current = { id: provider?.id ?? null, creating: isNew };
    modelKeys.current = (provider?.models ?? []).map(
      () => `manual-${++nextModelKey.current}`,
    );
    setConfigOpen(true);
    setPendingFailure(null);
    setModelSearch("");
    setModelFilter("all");
    setSelected(provider);
    setCreatingNew(isNew);
    setId(provider?.id ?? "");
    setDraft(
      provider
        ? {
            name: provider.name,
            protocol: provider.protocol,
            endpoint: provider.endpoint,
            auth: provider.auth,
            timeout_ms: provider.timeout_ms,
            max_request_bytes: provider.max_request_bytes?.toString() ?? "",
            ...(provider.headers ? { headers: provider.headers } : {}),
            models: structuredClone(provider.models),
          }
        : emptyProvider(),
    );
    setHeaderRows(toHeaderRows(provider?.headers));
    setSecret("");
    setKeyAction("retain");
    setError("");
    setStatus("");
    setDiscovery(null);
    setDeleteConfirm(false);
    setExpandedModelKey(null);
  };
  const load = async (reloadSelected = false) => {
    const ticket = generation.current;
    const requestId = ++listRequest.current;
    const intent = editIntent.current;
    try {
      const next = await request("provider.list");
      if (ticket !== generation.current || requestId !== listRequest.current)
        return;
      setProviders(next.items);
      if (intent !== editIntent.current || busyRef.current) return;
      const active = activeSelection.current;
      if (!active.creating && (!active.id || reloadSelected)) {
        const provider =
          next.items.find((item: PublicProvider) => item.id === active.id) ??
          next.items.find(
            (item: PublicProvider) => item.scope === "user" && !item.read_only,
          ) ??
          next.items[0];
        if (provider) edit(provider, false);
        else if (reloadSelected) edit(null, false);
      }
    } catch (failure) {
      if (
        ticket === generation.current &&
        requestId === listRequest.current &&
        intent === editIntent.current
      )
        setError(errorText(failure));
    }
  };
  useEffect(() => {
    generation.current++;
    busyRef.current = false;
    setBusy(false);
    setProviders([]);
    edit(null, false);
    void load();
    return () => {
      generation.current++;
    };
  }, [owner]);
  const mutate = async (method: string) => {
    if (busyRef.current) return;
    if (connectionReadonly && method === "provider.delete") return;
    const discovering = method === "provider.discover";
    if (!discovering) setDiscovery(null);
    const ticket = generation.current;
    const intent = editIntent.current;
    try {
      let providerId = selected?.id;
      if (!providerId && creatingNew && method === "provider.set") {
        const typedId = id.trim();
        const localId = typedId.startsWith("user:") ? typedId.slice(5) : typedId;
        if (!localId)
          throw Error(`provider.id: ${t("ownerSettings.providerIdRequired")}`);
        if (!/^[a-zA-Z0-9_-]{1,128}$/.test(localId))
          throw Error(`provider.id: ${t("ownerSettings.providerIdInvalid")}`);
        providerId = `user:${localId}`;
      }
      if (!providerId) return;
      let params: Record<string, unknown> = {
        provider_id: providerId,
        expected_revision: selected?.revision ?? 0,
      };
      if (method === "provider.set") {
        if (connectionReadonly) {
          validateModelOverlays(draft.models, "provider.models", false);
          params = { ...params, models: draft.models };
        } else {
          try {
            new URL(draft.endpoint);
          } catch {
            throw Error(`provider.endpoint: ${t("settingsUX.endpoint")}`);
          }
          for (const [index, model] of draft.models.entries()) {
            if (model.endpoint !== undefined) {
              try {
                new URL(model.endpoint);
              } catch {
                throw Error(
                  `provider.models[${index}].endpoint: ${t("settingsUX.endpoint")}`,
                );
              }
            }
          }
          const headers: Record<string, string> = {};
          const seenHeaders = new Set<string>();
          for (const row of headerRows) {
            const key = row.key.trim();
            if (!key && !row.value) continue;
            if (!key)
              throw Error(
                `provider.headers: ${t("ownerSettings.headerNameRequired")}`,
              );
            const lower = key.toLowerCase();
            if (seenHeaders.has(lower))
              throw Error(
                `provider.headers: ${t("ownerSettings.headerDuplicate")}`,
              );
            seenHeaders.add(lower);
            headers[key] = row.value;
          }
          const nextDraft: ProviderConfig = {
            name: draft.name,
            protocol: draft.protocol,
            endpoint: draft.endpoint,
            auth: draft.auth,
            timeout_ms: draft.timeout_ms,
            max_request_bytes: maxRequestBytes,
            ...(Object.keys(headers).length > 0 ? { headers } : {}),
            models: draft.models,
          };
          validateProviderConfig(nextDraft);
          if (keyAction === "replace" && !secret)
            throw Error(`provider.secret: ${t("ownerSettings.keyRequired")}`);
          params = {
            ...params,
            provider: nextDraft,
            ...(keyAction === "replace"
              ? { api_key: secret }
              : keyAction === "clear"
                ? { api_key: null }
                : {}),
          };
        }
      }
      busyRef.current = true;
      setBusy(true);
      setError("");
      if (discovering) {
        setStatus("");
        setDiscovery({ phase: "pending" });
      }
      const result = await request(method, params);
      if (ticket !== generation.current || intent !== editIntent.current)
        return;
      edit(method === "provider.delete" ? null : result, false);
      if (discovering) {
        setDiscovery({ phase: "success", count: result.discovered.length });
      } else {
        setStatus(t("ownerSettings.saved"));
      }
      await load();
    } catch (failure) {
      if (ticket === generation.current) {
        if (discovering) {
          setDiscovery({
            phase: "error",
            reason: errorText(failure),
            outcomeUnknown: failure instanceof CommandError && failure.outcomeUnknown,
          });
          return;
        }
        setError(errorText(failure));
        const path = failurePath(failure);
        const index = /^provider\.models\[(\d+)\]/.exec(path)?.[1];
        if (!connectionReadonly || index === undefined) setConfigOpen(true);
        if (index !== undefined) {
          setModelSearch("");
          setModelFilter("all");
          setExpandedModelKey(modelKeys.current[Number(index)] ?? null);
        }
        setPendingFailure({ path, message: errorText(failure) });
      }
    } finally {
      if (ticket === generation.current) {
        busyRef.current = false;
        setBusy(false);
      }
    }
  };
  const updateModel = (index: number, patch: Partial<ModelOverlay>) => {
    if (busyRef.current) return;
    editIntent.current++;
    setDraft((current) => ({
      ...current,
      models: current.models.map((model, at) =>
        at === index ? { ...model, ...patch } : model,
      ),
    }));
  };

  const upsertManualOverride = (
    model: ModelOverlay,
    patch: Partial<ModelOverlay>,
    rowKey: string,
  ) => {
    if (busyRef.current) return;
    editIntent.current++;
    if (!draft.models.some((m) => m.id === model.id))
      modelKeys.current.push(rowKey);
    setDraft((current) => {
      const idx = current.models.findIndex((m) => m.id === model.id);
      if (idx >= 0)
        return {
          ...current,
          models: current.models.map((m, i) =>
            i === idx ? { ...m, ...patch } : m,
          ),
        };
      return {
        ...current,
        models: [...current.models, { id: model.id, ...patch }],
      };
    });
  };
  const allModels = [
    ...draft.models.map((overlay, manualIndex) => {
      const discovered = selected?.discovered.find((m) => m.id === overlay.id);
      const model: ModelOverlay = {
        ...discovered,
        id: overlay.id,
        disabled: overlay.disabled ?? false,
      };
      for (const key of [
        "name",
        "variants",
        "context_window_tokens",
        "max_output_tokens",
        "protocol",
        "endpoint",
        "auth",
      ] as const) {
        const value = overlay[key];
        if (value !== undefined && !(Array.isArray(value) && !value.length))
          Object.assign(model, { [key]: value });
      }
      return {
        model,
        manualIndex: manualIndex as number | null,
        overridden: true,
        rowKey: modelKeys.current[manualIndex],
      };
    }),
    ...(selected?.discovered ?? [])
      .filter((model) => !draft.models.some((m) => m.id === model.id))
      .map((model) => {
        let rowKey = `discovered-${model.id}`;
        while (modelKeys.current.includes(rowKey)) rowKey += "-catalog";
        return {
          model,
          manualIndex: null as number | null,
          overridden: false,
          rowKey,
        };
      }),
  ];
  const mergedModels = allModels.filter(({ model, overridden, rowKey }) => {
    if (expandedModelKey === rowKey) return true;
    if (modelFilter === "enabled" && model.disabled) return false;
    if (modelFilter === "overridden" && !overridden) return false;
    const q = modelSearch.trim().toLowerCase();
    return !q || `${model.id} ${model.name ?? ""}`.toLowerCase().includes(q);
  });

  const renderProviderConfigForm = () => (
    <fieldset
      disabled={busy || connectionReadonly}
      className="settings-flat-fieldset"
    >
      {connectionReadonly && (
        <p className="inline-notice">{t("ownerSettings.adminReadonly")}</p>
      )}
      <div className="limits-grid">
        <label className="settings-form-group">
          {t("ownerSettings.providerId")}
          <input
            className="settings-input"
            placeholder={t("ownerSettings.providerIdHint")}
            value={id}
            disabled={!!selected}
            onChange={(e) => setId(e.target.value)}
            data-testid="provider-id"
            data-validation-path="provider.id"
            aria-describedby={
              creatingNew ? `${controlId}-private-id` : undefined
            }
          />
          {creatingNew && (
            <span id={`${controlId}-private-id`} className="settings-row-sub">
              {t("ownerSettings.privateIdHint")}
            </span>
          )}
        </label>
        {(["name", "endpoint"] as const).map((field) => (
          <label className="settings-form-group" key={field}>
            {t(`ownerSettings.${field}`)}
            <input
              className="settings-input"
              value={draft[field]}
              onChange={(e) => setDraft({ ...draft, [field]: e.target.value })}
              data-testid={`provider-${field}`}
              data-validation-path={`provider.${field}`}
            />
          </label>
        ))}
        <label className="settings-form-group">
          {t("ownerSettings.protocol")}
          <select
            className="settings-input"
            value={draft.protocol}
            onChange={(e) =>
              setDraft({
                ...draft,
                protocol: e.target.value as ProviderConfig["protocol"],
              })
            }
          >
            {MODEL_PROTOCOLS.map((protocol) => (
              <option key={protocol}>{protocol}</option>
            ))}
          </select>
        </label>
        <label className="settings-form-group">
          {t("ownerSettings.auth")}
          <select
            className="settings-input"
            value={draft.auth}
            onChange={(e) =>
              setDraft({
                ...draft,
                auth: e.target.value as ProviderConfig["auth"],
              })
            }
          >
            {["native", "bearer"].map((auth) => (
              <option key={auth}>{auth}</option>
            ))}
          </select>
        </label>
        <label className="settings-form-group">
          {t("ownerSettings.timeout_ms")}
          <input
            className="settings-input"
            type="number"
            min="1"
            step="1"
            value={draft.timeout_ms}
            data-validation-path="provider.timeout_ms"
            onChange={(e) =>
              setDraft({ ...draft, timeout_ms: Number(e.target.value) })
            }
          />
        </label>
        <label className="settings-form-group">
          {t("ownerSettings.max_request_bytes")}
          <input
            className="settings-input"
            inputMode="numeric"
            value={draft.max_request_bytes}
            placeholder={t("ownerSettings.requestBytesUnlimited")}
            data-validation-path="provider.max_request_bytes"
            onChange={(e) =>
              setDraft({
                ...draft,
                max_request_bytes: e.target.value,
              })
            }
          />
          {maxRequestBytes !== null &&
            Number.isSafeInteger(maxRequestBytes) &&
            maxRequestBytes > 0 && (
              <span className="settings-row-sub">
                {byteHint(maxRequestBytes)}
              </span>
            )}
        </label>
        <label className="settings-form-group">
          {t("ownerSettings.credential")}
          <span className="settings-row-sub">
            {t(
              selected?.api_key_configured
                ? "ownerSettings.keyConfigured"
                : "ownerSettings.keyAbsent",
            )}
          </span>
          <select
            className="settings-input"
            value={keyAction}
            onChange={(e) => {
              setKeyAction(e.target.value);
              setSecret("");
            }}
          >
            <option value="retain">{t("ownerSettings.keyRetain")}</option>
            <option value="replace">{t("ownerSettings.keyReplace")}</option>
            <option value="clear">{t("ownerSettings.keyClear")}</option>
          </select>
          {keyAction === "replace" && (
            <input
              className="settings-input"
              type="password"
              autoComplete="new-password"
              value={secret}
              onChange={(e) => setSecret(e.target.value)}
              data-testid="provider-secret"
              data-validation-path="provider.secret"
              aria-label={t("ownerSettings.newKey")}
            />
          )}
        </label>
      </div>
      {!connectionReadonly && (
        <div className="predicate-editor" style={{ marginTop: "var(--sp-3)" }}>
          <div className="providers-header-bar">
            <span className="limits-group-title">
              {t("ownerSettings.headers")}
            </span>
            <button
              type="button"
              className="ghost-btn"
              data-testid="provider-add-header"
              onClick={() => {
                editIntent.current++;
                setHeaderRows((rows) => [...rows, { key: "", value: "" }]);
              }}
            >
              + {t("ownerSettings.addHeader")}
            </button>
          </div>
          <p className="settings-row-sub">{t("ownerSettings.headersHint")}</p>
          {headerRows.map((row, idx) => (
            <div className="predicate-arg-row" key={idx}>
              <label className="settings-form-group">
                {t("ownerSettings.headerName")}
                <input
                  className="settings-input"
                  placeholder={t("ownerSettings.headerNamePlaceholder")}
                  value={row.key}
                  data-testid={`provider-header-name-${idx}`}
                  data-validation-path="provider.headers"
                  onChange={(e) => {
                    editIntent.current++;
                    const key = e.target.value;
                    setHeaderRows((rows) =>
                      rows.map((item, at) =>
                        at === idx ? { ...item, key } : item,
                      ),
                    );
                  }}
                />
              </label>
              <label className="settings-form-group">
                {t("ownerSettings.headerValue")}
                <input
                  className="settings-input"
                  value={row.value}
                  data-testid={`provider-header-value-${idx}`}
                  onChange={(e) => {
                    editIntent.current++;
                    const value = e.target.value;
                    setHeaderRows((rows) =>
                      rows.map((item, at) =>
                        at === idx ? { ...item, value } : item,
                      ),
                    );
                  }}
                />
              </label>
              <div className="settings-actions-row" style={{ margin: 0 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={() => {
                    editIntent.current++;
                    setHeaderRows((rows) =>
                      rows.filter((_, at) => at !== idx),
                    );
                  }}
                >
                  {t("ownerSettings.remove")}
                </button>
              </div>
            </div>
          ))}
        </div>
      )}
      <div className="settings-actions-row">
        <button
          className="primary-btn"
          data-testid="provider-save"
          onClick={() => void mutate("provider.set")}
        >
          {t("ownerSettings.save")}
        </button>
        {selected && (
          <button
            className="ghost-btn"
            onClick={() =>
              deleteConfirm
                ? void mutate("provider.delete")
                : setDeleteConfirm(true)
            }
          >
            {t(
              deleteConfirm
                ? "ownerSettings.confirmDelete"
                : "ownerSettings.delete",
            )}
          </button>
        )}
      </div>
    </fieldset>
  );

  return (
    <section
      ref={form}
      onChangeCapture={(event) => {
        if (!(
          event.target instanceof HTMLInputElement &&
          event.target.type === "search"
        ))
          editIntent.current++;
        clearFailure(form.current);
      }}
      className="settings-ergonomics providers-stack"
      data-testid="providers-settings"
      aria-busy={busy && discovery === null}
    >
      <p className="settings-description">{t("ownerSettings.providersHint")}</p>
      {error && (
        <p className="inline-notice" data-tone="danger" role="alert">
          {error}
        </p>
      )}
      {status && (
        <p className="inline-notice" role="status">
          {status}
        </p>
      )}

      {/* Provider configuration accordion with a separate active-provider model list */}
      <div className="providers-header-bar">
        <span className="limits-group-title">
          {t("ownerSettings.provider")}
        </span>
        <div className="settings-actions-row" style={{ margin: 0 }}>
          <button
            type="button"
            className="ghost-btn"
            disabled={busy}
            onClick={() => void load(true)}
          >
            {t("ownerSettings.reload")}
          </button>
          <button
            type="button"
            className="ghost-btn"
            disabled={busy}
            onClick={() => edit(null, true)}
          >
            + {t("ownerSettings.newProvider")}
          </button>
        </div>
      </div>

      {(() => {
        const renderModelsSection = () => (
          <div
            className="provider-models-card"
            data-testid="provider-discovered"
          >
            <div>
              <div className="providers-header-bar">
                <span className="limits-group-title">
                  {t("ownerSettings.modelsCardTitle")}
                  {selected ? ` · ${selected.name}` : ""}
                </span>
                <div className="model-row-actions">
                  <span className="limit-source-pill">{mergedModels.length}</span>
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={busy || !selected}
                    onClick={() => void mutate("provider.discover")}
                    data-testid="provider-discover"
                  >
                    {t("ownerSettings.discover")}
                  </button>
                  {connectionReadonly && (
                    <button
                      type="button"
                      className="primary-btn"
                      disabled={busy}
                      onClick={() => void mutate("provider.set")}
                      data-testid="provider-models-save"
                    >
                      {t("ownerSettings.saveModels")}
                    </button>
                  )}
                </div>
              </div>
              <div role="status">
                {discovery?.phase === "pending" && (
                  <p className="inline-notice">
                    {t("ownerSettings.discovering")}
                  </p>
                )}
                {discovery?.phase === "success" && (
                  <p className="inline-notice" data-tone="success">
                    {t("ownerSettings.discoveryComplete", { count: discovery.count })}
                  </p>
                )}
              </div>
              {discovery?.phase === "error" && (
                <p className="inline-notice" data-tone="danger" role="alert">
                  {t(
                    discovery.outcomeUnknown
                      ? "ownerSettings.discoveryOutcomeUnknown"
                      : "ownerSettings.discoveryFailed",
                    { reason: discovery.reason },
                  )}
                </p>
              )}
            </div>

            <div className="model-toolbar">
              <input
                type="search"
                className="settings-input model-toolbar-search"
                placeholder={t("ownerSettings.modelsSearchPlaceholder")}
                aria-label={t("ownerSettings.modelsSearchPlaceholder")}
                value={modelSearch}
                onChange={(e) => {
                  setExpandedModelKey(null);
                  setModelSearch(e.target.value);
                }}
              />
              <div className="mc-seg-group" role="group">
                {(["all", "enabled", "overridden"] as const).map(
                  (filterKey) => (
                    <button
                      key={filterKey}
                      type="button"
                      className="mc-seg-btn"
                      aria-pressed={modelFilter === filterKey}
                      onClick={() => {
                        setExpandedModelKey(null);
                        setModelFilter(filterKey);
                      }}
                    >
                      {t(`ownerSettings.modelsFilter.${filterKey}`)}
                    </button>
                  ),
                )}
              </div>
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => {
                  editIntent.current++;
                  const used = new Set(allModels.map(({ model }) => model.id));
                  let suffix = draft.models.length + 1;
                  while (used.has(`custom-model-${suffix}`)) suffix++;
                  const newId = `custom-model-${suffix}`;
                  const rowKey = `manual-${++nextModelKey.current}`;
                  modelKeys.current.push(rowKey);
                  setDraft((current) => ({
                    ...current,
                    models: [...current.models, { id: newId }],
                  }));
                  setExpandedModelKey(rowKey);
                }}
              >
                {t("ownerSettings.addModel")}
              </button>
            </div>

            <div className="model-table-list">
              {mergedModels.length === 0 ? (
                <p className="workspace-flyout-empty">
                  {t("ownerSettings.modelsEmpty")}
                </p>
              ) : (
                mergedModels.map(
                  ({ model, manualIndex, overridden, rowKey }) => {
                    const overlay: ModelOverlay =
                      manualIndex === null
                        ? { id: model.id }
                        : draft.models[manualIndex];
                    const updateRow = (patch: Partial<ModelOverlay>) => {
                      if (busyRef.current) return;
                      if (manualIndex === null)
                        upsertManualOverride(model, patch, rowKey);
                      else updateModel(manualIndex, patch);
                    };
                    const expanded = expandedModelKey === rowKey;
                    const enabled = !model.disabled;
                    const textFields = connectionReadonly
                      ? (["id", "name"] as const)
                      : (["id", "name", "endpoint"] as const);
                    return (
                      <div
                        className="model-row-card"
                        key={rowKey}
                        data-model-id={model.id}
                        data-testid={
                          manualIndex !== null
                            ? "provider-model-row"
                            : undefined
                        }
                      >
                        <div className="model-row-head">
                          <div
                            className="model-id-group"
                            title={`${model.name ?? model.id} (${model.id})`}
                          >
                            <span
                              className="model-status-dot"
                              data-enabled={enabled}
                            />
                            <span className="model-name-text">
                              {model.name || model.id}
                            </span>
                            <span className="model-id-text">{model.id}</span>
                            {model.context_window_tokens && (
                              <span className="limit-source-pill">
                                {Math.round(model.context_window_tokens / 1000)}
                                K
                              </span>
                            )}
                            {overridden && (
                              <span className="limit-source-pill">
                                {t("ownerSettings.modelsFilter.overridden")}
                              </span>
                            )}
                          </div>
                          <div className="model-row-actions">
                            <button
                              type="button"
                              className="mc-state-btn"
                              data-enabled={enabled}
                              disabled={busy}
                              onClick={() => {
                                if (manualIndex !== null) {
                                  updateModel(manualIndex, {
                                    disabled: enabled,
                                  });
                                } else {
                                  upsertManualOverride(
                                    model,
                                    { disabled: enabled },
                                    rowKey,
                                  );
                                }
                              }}
                            >
                              <span
                                className="model-status-dot"
                                data-enabled={enabled}
                              />
                              <span>
                                {t(
                                  enabled
                                    ? "ownerSettings.modelEnabled"
                                    : "ownerSettings.modelDisabled",
                                )}
                              </span>
                            </button>
                            <button
                              type="button"
                              className="ghost-btn action-fixed-edit"
                              disabled={busy}
                              aria-expanded={expanded}
                              aria-controls={`${controlId}-model-${encodeURIComponent(rowKey)}`}
                              aria-label={`${t(expanded ? "ownerSettings.collapseOverride" : "ownerSettings.editOverride")} · ${model.id}`}
                              onClick={() => {
                                setExpandedModelKey(expanded ? null : rowKey);
                              }}
                            >
                              {t(
                                expanded
                                  ? "ownerSettings.collapseOverride"
                                  : "ownerSettings.editOverride",
                              )}
                            </button>
                          </div>
                        </div>

                        {expanded && (
                          <div
                            className="model-expand-grid"
                            id={`${controlId}-model-${encodeURIComponent(rowKey)}`}
                          >
                            <fieldset
                              disabled={busy}
                              className="settings-flat-fieldset model-expand-fields"
                            >
                              {textFields.map((field) => (
                                <label
                                  className="settings-form-group"
                                  key={field}
                                >
                                  {t(`ownerSettings.model.${field}`)}
                                  <input
                                    className="settings-input"
                                    disabled={busy}
                                    value={overlay[field] ?? ""}
                                    data-validation-path={
                                      manualIndex === null
                                        ? undefined
                                        : `provider.models[${manualIndex}].${field}`
                                    }
                                    onChange={(e) =>
                                      updateRow({
                                        [field]: e.target.value || undefined,
                                      })
                                    }
                                  />
                                </label>
                              ))}
                              <label className="settings-form-group">
                                {t("ownerSettings.model.variants")}
                                <input
                                  className="settings-input"
                                  disabled={busy}
                                  value={overlay.variants?.join(", ") ?? ""}
                                  onChange={(e) =>
                                    updateRow({
                                      variants: e.target.value
                                        .split(",")
                                        .map((v) => v.trim())
                                        .filter(Boolean),
                                    })
                                  }
                                />
                              </label>
                              <label className="settings-form-group">
                                {t("ownerSettings.model.capacity")}
                                <input
                                  className="settings-input"
                                  type="number"
                                  min="1"
                                  disabled={busy}
                                  value={overlay.context_window_tokens ?? ""}
                                  data-validation-path={
                                    manualIndex === null
                                      ? undefined
                                      : `provider.models[${manualIndex}].context_window_tokens`
                                  }
                                  onChange={(e) =>
                                    updateRow({
                                      context_window_tokens: e.target.value
                                        ? Number(e.target.value)
                                        : undefined,
                                    })
                                  }
                                />
                              </label>
                              <label className="settings-form-group">
                                {t("ownerSettings.model.maxOutput")}
                                <input
                                  className="settings-input"
                                  type="number"
                                  min="1"
                                  max="4294967295"
                                  placeholder={t(
                                    "ownerSettings.defaultValuePlaceholder",
                                    {
                                      value: String(
                                        model.max_output_tokens ?? 32_768,
                                      ),
                                    },
                                  )}
                                  disabled={busy}
                                  value={overlay.max_output_tokens ?? ""}
                                  data-validation-path={
                                    manualIndex === null
                                      ? undefined
                                      : `provider.models[${manualIndex}].max_output_tokens`
                                  }
                                  onChange={(e) =>
                                    updateRow({
                                      max_output_tokens: e.target.value
                                        ? Number(e.target.value)
                                        : undefined,
                                    })
                                  }
                                />
                                {model.provider_output_token_limit !== undefined && (
                                  <span>
                                    {t("ownerSettings.model.providerOutputLimit", {
                                      limit: model.provider_output_token_limit,
                                    })}
                                  </span>
                                )}
                              </label>
                              {!connectionReadonly && (
                                <>
                                  <label className="settings-form-group">
                                    {t("ownerSettings.protocol")}
                                    <select
                                      className="settings-input"
                                      disabled={busy}
                                      value={overlay.protocol ?? ""}
                                      onChange={(e) =>
                                        updateRow({
                                          protocol: e.target.value
                                            ? (e.target
                                                .value as ModelOverlay["protocol"])
                                            : undefined,
                                        })
                                      }
                                    >
                                      <option value="">
                                        {t("ownerSettings.inherit")}
                                      </option>
                                      {MODEL_PROTOCOLS.map((protocol) => (
                                        <option key={protocol}>{protocol}</option>
                                      ))}
                                    </select>
                                  </label>
                                  <label className="settings-form-group">
                                    {t("ownerSettings.auth")}
                                    <select
                                      className="settings-input"
                                      disabled={busy}
                                      value={overlay.auth ?? ""}
                                      onChange={(e) =>
                                        updateRow({
                                          auth: e.target.value
                                            ? (e.target
                                                .value as ModelOverlay["auth"])
                                            : undefined,
                                        })
                                      }
                                    >
                                      <option value="">
                                        {t("ownerSettings.inherit")}
                                      </option>
                                      <option value="native">native</option>
                                      <option value="bearer">bearer</option>
                                    </select>
                                  </label>
                                </>
                              )}
                              <div className="settings-actions-row">
                                {manualIndex !== null && (
                                  <button
                                    type="button"
                                    className="ghost-btn"
                                    disabled={busy}
                                    onClick={() => {
                                      editIntent.current++;
                                      modelKeys.current.splice(manualIndex, 1);
                                      setDraft((current) => ({
                                        ...current,
                                        models: current.models.filter(
                                          (_, at) => at !== manualIndex,
                                        ),
                                      }));
                                      setExpandedModelKey(null);
                                    }}
                                  >
                                    {t("ownerSettings.remove")}
                                  </button>
                                )}
                              </div>
                            </fieldset>
                          </div>
                        )}
                      </div>
                    );
                  },
                )
              )}
            </div>
          </div>
        );

        return (
          <>
            <div className="providers-accordion-card">
              {creatingNew && (
                <div
                  className="provider-acc-item"
                  data-open="true"
                  data-selected="true"
                >
                  <div className="provider-acc-head">
                    <div className="model-id-group">
                      <span className="limit-tile-label">
                        {t("ownerSettings.newProvider")}
                      </span>
                    </div>
                  </div>
                  <div className="provider-acc-body">
                    <div className="provider-subcard">
                      {renderProviderConfigForm()}
                    </div>
                  </div>
                </div>
              )}

              {providers.map((provider) => {
                const isSelected = !creatingNew && selected?.id === provider.id;
                const isOpen = isSelected && configOpen;
                const modelCount = new Set(
                  [...provider.discovered, ...provider.models].map(
                    (model) => model.id,
                  ),
                ).size;
                return (
                  <div
                    className="provider-acc-item"
                    data-open={isOpen}
                    data-selected={isSelected}
                    key={provider.id}
                  >
                    <button
                      type="button"
                      className="provider-acc-head"
                      aria-expanded={isOpen}
                      aria-controls={`${controlId}-provider-${encodeURIComponent(provider.id)}`}
                      data-provider-id={provider.id}
                      disabled={busy}
                      onClick={() => {
                        if (busyRef.current) return;
                        if (selected?.id === provider.id && !creatingNew)
                          setConfigOpen((open) => !open);
                        else edit(provider, false);
                      }}
                    >
                      <div className="model-id-group">
                        <span
                          className="model-status-dot"
                          data-enabled={provider.api_key_configured}
                          role="img"
                          aria-label={t(
                            provider.api_key_configured
                              ? "ownerSettings.keyConfigured"
                              : "ownerSettings.keyAbsent",
                          )}
                          title={t(
                            provider.api_key_configured
                              ? "ownerSettings.keyConfigured"
                              : "ownerSettings.keyAbsent",
                          )}
                        />
                        <span className="limit-tile-label">
                          {provider.name}
                        </span>
                        <span className="limit-source-pill">
                          {provider.protocol}
                        </span>
                        <span className="limit-source-pill">
                          {t(`ownerSettings.source.${provider.scope}`)}
                        </span>
                      </div>
                      <div className="model-row-actions">
                        <span className="limit-source-pill">{modelCount}</span>
                        <span className="settings-row-sub">
                          {t(
                            isOpen
                              ? "ownerSettings.collapseConfig"
                              : "ownerSettings.expandConfig",
                          )}
                        </span>
                        <svg
                          className="provider-acc-chevron"
                          data-open={isOpen}
                          width="14"
                          height="14"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="2"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                          aria-hidden="true"
                        >
                          <polyline points="6 9 12 15 18 9" />
                        </svg>
                      </div>
                    </button>
                    {isOpen && (
                      <div
                        className="provider-acc-body"
                        id={`${controlId}-provider-${encodeURIComponent(provider.id)}`}
                      >
                        <div className="provider-subcard">
                          {renderProviderConfigForm()}
                        </div>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
            {(selected || creatingNew) && renderModelsSection()}
          </>
        );
      })()}

      <p className="settings-description">{t("ownerSettings.discoveryHint")}</p>
      <div className="settings-actions-row">
        <button
          className="ghost-btn"
          disabled={busy}
          onClick={() => void dispatch({ type: "RefreshModelMetadata" })}
        >
          {t("ownerSettings.metadataRefresh")}
        </button>
      </div>
    </section>
  );
}
