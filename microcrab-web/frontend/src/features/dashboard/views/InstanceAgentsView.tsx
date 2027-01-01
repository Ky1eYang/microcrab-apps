import { useCallback, useEffect, useId, useRef, useState, type FormEvent } from "react";
import {
  fetchInstanceAgents,
  restoreInstanceAgent,
  retireInstanceAgent,
  setDefaultInstanceAgent,
  uploadInstanceAgent,
  type InstanceAgentDto,
} from "../../../client/instance";
import { t } from "../../../i18n";

export function InstanceAgentsView({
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
  const [items, setItems] = useState<InstanceAgentDto[]>([]);

  const [agentId, setAgentId] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [isDefault, setIsDefault] = useState(false);
  const [file, setFile] = useState<File | null>(null);
  const fileRef = useRef<HTMLInputElement>(null);

  const requestSeqRef = useRef(0);
  const mutationSeqRef = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);

  const clearPrivilegedState = useCallback(() => {
    setItems([]);
    setNotice("");
    setFile(null);
    if (fileRef.current) fileRef.current.value = "";
  }, []);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++requestSeqRef.current;
    setLoading(true);
    setError("");
    try {
      const res = await fetchInstanceAgents(apiBase, controller.signal);
      if (controller.signal.aborted || seq !== requestSeqRef.current) return;
      if (!res.ok) {
        clearPrivilegedState();
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setItems(res.data.items);
      if (!res.data.has_default) setIsDefault(true);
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
      abortRef.current?.abort();
      requestSeqRef.current += 1;
      clearPrivilegedState();
    };
  }, [clearPrivilegedState]);

  useEffect(() => {
    void load();
    return () => {
      abortRef.current?.abort();
    };
  }, [load, refreshSignal]);

  const handleUpload = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!file) {
      setError(t("instance.agents.fileRequired"));
      return;
    }
    if (file.size > 32 * 1024 * 1024) {
      setError(t("instance.agents.fileTooLarge"));
      return;
    }
    const trimmedId = agentId.trim();
    const existing = items.find((i) => i.agent_id === trimmedId);
    let replaceExisting = false;
    let allowClearDefault = false;
    let expectedRevision = 0;
    if (existing) {
      if (!window.confirm(t("instance.agents.confirmReplace", { id: trimmedId }))) {
        return;
      }
      if (existing.is_default && !isDefault) {
        if (!window.confirm(t("instance.agents.confirmRetireDefault", { id: trimmedId }))) {
          return;
        }
        allowClearDefault = true;
      }
      replaceExisting = true;
      expectedRevision = existing.revision;
    }
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setNotice("");
    setBusy(true);
    try {
      const res = await uploadInstanceAgent(apiBase, file, {
        operation_id: crypto.randomUUID(),
        agent_id: trimmedId,
        expected_revision: expectedRevision,
        replace_existing: replaceExisting,
        is_default: isDefault,
        ...(allowClearDefault ? { allow_clear_default: true } : {}),
        ...(displayName.trim() ? { display_name: displayName.trim() } : {}),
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
      setAgentId("");
      setDisplayName("");
      setFile(null);
      if (fileRef.current) fileRef.current.value = "";
      setIsDefault(false);
      setNotice(
        res.data.restart_required
          ? t("instance.agents.uploadedRestart")
          : t("instance.agents.uploaded"),
      );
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
    item: InstanceAgentDto,
  ) => {
    let allowClearDefault = false;
    if (kind === "retire" && item.is_default) {
      if (!window.confirm(t("instance.agents.confirmRetireDefault", { id: item.agent_id }))) {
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
          ? await setDefaultInstanceAgent(apiBase, item.agent_id, payload)
          : kind === "retire"
            ? await retireInstanceAgent(apiBase, item.agent_id, payload)
            : await restoreInstanceAgent(apiBase, item.agent_id, payload);
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          clearPrivilegedState();
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setNotice(
        res.data.restart_required
          ? t("instance.agents.uploadedRestart")
          : t("instance.agents.updated"),
      );
      await load();
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  return (
    <div className="sb-view-container" data-testid="instance-agents-view">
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
          {t("instance.agents.listTitle")}
        </h2>
        <p className="setup-help">{t("instance.agents.isolationNote")}</p>
        {items.length === 0 ? (
          <p className="setup-help">{t("instance.agents.empty")}</p>
        ) : (
          <div className="setup-form">
            {items.map((item) => (
              <div key={item.agent_id} className="setup-field">
                <div>
                  <strong className="monospace-text">{item.display_name}</strong>{" "}
                  <span className="setup-help">
                    ({item.agent_id} · rev {item.revision} · {item.source_kind} · {item.status}
                    {item.is_default ? ` · ${t("instance.agents.defaultBadge")}` : ""})
                  </span>
                </div>
                <div className="setup-help monospace-text">
                  {item.sha256.slice(0, 12)} · {item.abi_version ?? "—"} ·{" "}
                  {item.modes.map((m) => `${m.agent}/${m.mode}`).join(", ") || "—"}
                </div>
                {item.declared_imports.length > 0 ? (
                  <div className="setup-help monospace-text">
                    {t("instance.agents.imports")}: {item.declared_imports.join(", ")}
                  </div>
                ) : null}
                <div className="auth-actions">
                  {item.status === "active" && !item.is_default ? (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={busy}
                      onClick={() => void runAction("default", item)}
                    >
                      {t("instance.agents.setDefault")}
                    </button>
                  ) : null}
                  {item.status === "active" ? (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={busy}
                      onClick={() => void runAction("retire", item)}
                    >
                      {t("instance.agents.retire")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={busy}
                      onClick={() => void runAction("restore", item)}
                    >
                      {t("instance.agents.restore")}
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>
        )}
      </section>

      <section className="sb-card p-4" aria-labelledby={`${formId}-upload`}>
        <h2 id={`${formId}-upload`} className="text-sm font-semibold">
          {t("instance.agents.uploadTitle")}
        </h2>
        <form method="post" className="setup-form" onSubmit={handleUpload}>
          <div className="setup-field">
            <label htmlFor={`${formId}-id`}>{t("instance.agents.idLabel")}</label>
            <input
              id={`${formId}-id`}
              type="text"
              value={agentId}
              onChange={(e) => setAgentId(e.target.value)}
              required
            />
          </div>
          <div className="setup-field">
            <label htmlFor={`${formId}-name`}>{t("instance.agents.nameLabel")}</label>
            <input
              id={`${formId}-name`}
              type="text"
              value={displayName}
              onChange={(e) => setDisplayName(e.target.value)}
            />
          </div>
          <div className="setup-field">
            <label htmlFor={`${formId}-file`}>{t("instance.agents.fileLabel")}</label>
            <input
              ref={fileRef}
              id={`${formId}-file`}
              type="file"
              accept=".wasm,application/wasm"
              onChange={(e) => setFile(e.target.files?.[0] ?? null)}
              required
            />
          </div>
          <label className="setup-radio-row">
            <input
              type="checkbox"
              checked={isDefault}
              onChange={(e) => setIsDefault(e.target.checked)}
            />
            <span>{t("instance.agents.markDefault")}</span>
          </label>
          <div className="auth-actions">
            <button type="submit" className="primary-btn" disabled={busy}>
              {t("instance.agents.upload")}
            </button>
          </div>
        </form>
      </section>
    </div>
  );
}
