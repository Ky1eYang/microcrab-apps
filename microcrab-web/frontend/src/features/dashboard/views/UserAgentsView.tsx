import React, { useCallback, useEffect, useRef, useState } from "react";
import { formatLibraryBytes, type PersonalLibraryQuota } from "../../../client/library";
import type { UserAgentItem } from "../../../client/user-agents";
import { t } from "../../../i18n";
import { useApp, useAppStore } from "../../../state";
import { StorageQuotaBar } from "../components/StorageQuotaBar";

function sourceBadgeLabel(source: UserAgentItem["source"]): string {
  switch (source) {
    case "shared_root":
      return t("userAgents.source.sharedRoot");
    case "shared_root_ref":
      return t("userAgents.source.sharedRootRef");
    case "personal":
      return t("userAgents.source.personal");
  }
}

function agentLabel(agent: UserAgentItem["probe"]["agents"][number], probed: boolean) {
  const [mode] = agent.modes;
  return probed && mode && agent.modes.length === 1
    ? `${agent.name} / ${mode.name}`
    : `${agent.name} (${agent.modes.length})`;
}

export const UserAgentsView: React.FC<{
  owner?: string;
  refreshSignal?: number;
}> = ({ owner, refreshSignal = 0 }) => {
  const { state, dispatch } = useApp();
  const store = useAppStore();
  const api = store.api;
  const userId =
    owner ??
    (state.authSession?.authenticated
      ? state.authSession.principal?.owner
      : undefined);
  const activeProjectId =
    state.sessions.find((s) => s.id === state.sessionId)?.projectID ??
    state.draftWorkspace.projectId ??
    undefined;

  const fileInputRef = useRef<HTMLInputElement>(null);
  const [items, setItems] = useState<UserAgentItem[]>([]);
  const [quota, setQuota] = useState<PersonalLibraryQuota | null>(null);
  const [loading, setLoading] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [probingAll, setProbingAll] = useState(false);
  const [busyDigest, setBusyDigest] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  const toast = (text: string, kind: "info" | "warn" = "info") => {
    setNotice(text);
    void dispatch({ type: "ShowToast", text, kind });
  };

  const load = useCallback(async () => {
    if (!userId) return;
    setLoading(true);
    setError("");
    try {
      const res = await api.listUserAgents(userId, activeProjectId);
      setItems(res.items);
      setQuota(res.quota);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [api, userId, activeProjectId]);

  useEffect(() => {
    void load();
  }, [load, refreshSignal]);

  const handleUpload = async (files: FileList | null) => {
    const file = files?.[0];
    if (!file || !userId) return;
    setUploading(true);
    setError("");
    try {
      const res = await api.uploadUserAgent(userId, file, activeProjectId);
      if (fileInputRef.current) fileInputRef.current.value = "";
      setQuota(res.quota);
      if (res.deduplicated) {
        toast(
          t("userAgents.toast.deduped", {
            filename: res.entry.shared_root_filename ?? res.entry.filename,
          }),
        );
      } else {
        toast(
          t("userAgents.toast.uploaded", {
            filename: res.entry.filename,
            bytes: formatLibraryBytes(res.charged_bytes),
          }),
        );
      }
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setUploading(false);
    }
  };

  const handleProbeAll = async () => {
    if (!userId) return;
    setProbingAll(true);
    setError("");
    try {
      const res = await api.probeUserAgents(userId, activeProjectId);
      setItems(res.items);
      setQuota(res.quota);
      const unhealthy = res.items.filter((i) => i.probe.healthy === false).length;
      toast(
        t("userAgents.toast.probedAll", {
          total: res.items.length,
          unhealthy,
        }),
        unhealthy > 0 ? "warn" : "info",
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setProbingAll(false);
    }
  };

  const handleProbeOne = async (item: UserAgentItem) => {
    if (!userId || !item.sha256) return;
    setBusyDigest(item.sha256);
    setError("");
    try {
      const res = await api.probeUserAgent(userId, item.sha256, activeProjectId);
      setItems((prev) =>
        prev.map((row) => (row.sha256 === item.sha256 ? res.item : row)),
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyDigest(null);
    }
  };

  const handleToggleEnabled = async (item: UserAgentItem) => {
    if (!userId || !item.sha256) return;
    setBusyDigest(item.sha256);
    setError("");
    try {
      const res = await api.setUserAgentEnabled(
        userId,
        item.sha256,
        !item.enabled,
      );
      setItems((prev) =>
        prev.map((row) => (row.sha256 === item.sha256 ? res.item : row)),
      );
      setQuota(res.quota);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyDigest(null);
    }
  };

  const handleDelete = async (item: UserAgentItem) => {
    if (!userId || !item.sha256) return;
    setBusyDigest(item.sha256);
    setError("");
    try {
      const res = await api.deleteUserAgent(userId, item.sha256);
      setQuota(res.quota);
      toast(t("userAgents.toast.deleted", { filename: item.filename }));
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyDigest(null);
    }
  };

  if (!userId) {
    return (
      <div className="sb-card p-6 text-xs text-neutral-400" role="status">
        {t("usage.authRequired")}
      </div>
    );
  }

  return (
    <div className="space-y-4" data-testid="user-agents-view">
      <div className="sb-card p-5 space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="space-y-1 min-w-0">
            <h3 className="text-sm font-semibold text-white">
              {t("userAgents.header.title")}
            </h3>
            <p className="text-xs text-neutral-400">
              {t("userAgents.header.desc")}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2 shrink-0">
            <button
              type="button"
              className="sb-btn sb-btn-secondary"
              disabled={probingAll || loading}
              data-testid="user-agents-probe-all"
              onClick={() => void handleProbeAll()}
            >
              {probingAll
                ? t("userAgents.actions.probing")
                : t("userAgents.actions.probeAll")}
            </button>
            <button
              type="button"
              className="sb-btn sb-btn-secondary"
              disabled={loading}
              onClick={() => void load()}
            >
              {loading
                ? t("personalLibrary.actions.loading")
                : t("personalLibrary.actions.refresh")}
            </button>
            <label
              className="sb-btn sb-btn-primary cursor-pointer"
              data-testid="user-agents-upload"
            >
              <input
                ref={fileInputRef}
                type="file"
                accept=".wasm,application/wasm"
                className="hidden"
                disabled={uploading}
                onChange={(e) => void handleUpload(e.target.files)}
              />
              {uploading
                ? t("personalLibrary.actions.uploading")
                : t("userAgents.actions.uploadWasm")}
            </label>
          </div>
        </div>

        {quota && <StorageQuotaBar quota={quota} showEntries={false} />}

        {error && (
          <div
            className="sb-card p-3.5 border border-rose-500/20 bg-rose-500/10 text-rose-400 text-xs"
            role="alert"
          >
            {error}
          </div>
        )}
        {notice && !error && (
          <div className="text-xs text-neutral-300" role="status">
            {notice}
          </div>
        )}
      </div>

      {items.length === 0 ? (
        <div className="sb-card p-6 text-xs text-neutral-400" role="status">
          {loading ? t("console.loading") : t("userAgents.empty")}
        </div>
      ) : (
        <div className="space-y-2">
          {items.map((item) => {
            const busy = busyDigest === item.sha256;
            const canDelete =
              item.source === "personal" || item.source === "shared_root_ref";
            return (
              <div
                key={`${item.sha256 || item.filename}:${item.source}`}
                className="sb-card p-4 space-y-2"
                data-testid={`user-agent-row-${item.filename}`}
              >
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="space-y-1 min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-mono text-xs font-semibold text-white">
                        {item.filename}
                      </span>
                      <span className="sb-tag-pill">
                        {sourceBadgeLabel(item.source)}
                      </span>
                      <span
                        className={`sb-tag-pill ${
                          item.probe.healthy === null
                            ? ""
                            : item.probe.healthy
                            ? "sb-tag-pill-accent"
                            : "sb-tag-pill-danger"
                        }`}
                      >
                        {item.probe.healthy === null
                          ? t("userAgents.status.unprobed")
                          : item.probe.healthy
                          ? t("userAgents.status.healthy")
                          : t("userAgents.status.unhealthy")}
                      </span>
                      {!item.enabled && (
                        <span className="sb-tag-pill sb-tag-pill-warn">
                          {t("userAgents.status.disabled")}
                        </span>
                      )}
                      {item.restore_only && (
                        <span className="sb-tag-pill">
                          {t("userAgents.status.restoreOnly")}
                        </span>
                      )}
                    </div>
                    <div className="flex flex-wrap items-center gap-3 text-[11px] text-neutral-400 font-mono">
                      {item.sha256 && (
                        <span>sha256:{item.sha256.slice(0, 12)}</span>
                      )}
                      <span>
                        {t("userAgents.meta.fileBytes", {
                          size: formatLibraryBytes(item.bytes),
                        })}
                      </span>
                      <span>
                        {item.charged_bytes === 0
                          ? t("userAgents.meta.zeroCharge")
                          : t("userAgents.meta.chargedBytes", {
                              size: formatLibraryBytes(item.charged_bytes),
                            })}
                      </span>
                      {item.probe.abi_version && (
                        <span>ABI {item.probe.abi_version}</span>
                      )}
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center gap-2 shrink-0">
                    <button
                      type="button"
                      className="sb-btn sb-btn-secondary sb-btn-sm"
                      disabled={busy || !item.sha256}
                      onClick={() => void handleProbeOne(item)}
                    >
                      {t("userAgents.actions.probe")}
                    </button>
                    <button
                      type="button"
                      className="sb-btn sb-btn-secondary sb-btn-sm"
                      disabled={busy || !item.sha256}
                      onClick={() => void handleToggleEnabled(item)}
                    >
                      {item.enabled
                        ? t("userAgents.actions.disable")
                        : t("userAgents.actions.enable")}
                    </button>
                    {canDelete && (
                      <button
                        type="button"
                        className="sb-btn sb-btn-danger sb-btn-sm"
                        disabled={busy || !item.sha256}
                        onClick={() => void handleDelete(item)}
                      >
                        {t("userAgents.actions.delete")}
                      </button>
                    )}
                  </div>
                </div>

                {item.probe.agents.length > 0 && (
                  <div className="space-y-2 text-[11px]">
                    <div className="flex flex-wrap items-center gap-2">
                      {item.probe.agents.map((ag) => (
                        <span
                          key={agentLabel(ag, item.probe.healthy !== null)}
                          className="sb-mount-chip font-mono"
                        >
                          {agentLabel(ag, item.probe.healthy !== null)}
                        </span>
                      ))}
                      {item.probe.agents.some(
                        (ag) => !!ag.prompt_overrides?.action_review,
                      ) && (
                        <span className="sb-tag-pill sb-tag-pill-warn">
                          {t("promptSettings.actionReviewOverrideWarning")}
                        </span>
                      )}
                      {item.probe.capabilities.map((cap) => (
                        <span key={cap} className="sb-tag-pill font-mono">
                          {cap}
                        </span>
                      ))}
                    </div>
                    {item.probe.agents.map((ag) => {
                      const entries = (
                        [
                          ["compact", "compact_template"],
                          ["auto_compact", "auto_compact_template"],
                          ["rename", "rename_template"],
                          ["action_review", "action_review_template"],
                        ] as const
                      ).filter(([key]) => !!ag.prompt_overrides?.[key]);
                      if (entries.length === 0) return null;
                      return (
                        <details
                          key={agentLabel(ag, item.probe.healthy !== null)}
                          className="text-neutral-300"
                        >
                          <summary className="cursor-pointer">
                            {agentLabel(ag, item.probe.healthy !== null)} · {t("promptSettings.agentOverrides")} (
                            {entries.map(([key]) => key).join(", ")})
                          </summary>
                          <div className="mt-1 space-y-1">
                            {entries.map(([key, field]) => (
                              <div key={key}>
                                <div className="text-neutral-400">
                                  {t(`promptSettings.${field}`)}
                                </div>
                                <pre className="p-2 rounded bg-dash-terminal overflow-x-auto font-mono whitespace-pre-wrap">
                                  {ag.prompt_overrides?.[key]}
                                </pre>
                              </div>
                            ))}
                          </div>
                        </details>
                      );
                    })}
                  </div>
                )}

                {!item.probe.healthy && item.probe.diagnostic && (
                  <div className="sb-agent-diag font-mono" role="status">
                    {item.probe.failure_phase
                      ? `[${item.probe.failure_phase}${item.probe.failure_code ? `:${item.probe.failure_code}` : ""}] `
                      : ""}
                    {item.probe.diagnostic}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
};
