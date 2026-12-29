import { useCallback, useEffect, useRef, useState } from "react";
import {
  deleteBrowserWorkspaceEntry,
  exportBrowserWorkspaceZip,
  listBrowserPyEnv,
  listBrowserWorkspaceEntries,
  readBrowserSandboxStats,
  readBrowserWorkspaceFile,
  runBrowserSandboxCleanup,
  uploadBrowserWorkspaceFile,
  type BrowserPyEnvListing,
  type BrowserSandboxStats,
  type BrowserWorkspaceEntry,
} from "../../client/browser-host";
import { readWispConfig } from "../../client/wisp-config";
import {
  DEFAULT_PYODIDE_BASE_URL,
  DEFAULT_PYPI_INDEX_URL,
  readPythonRepoConfig,
  resetPythonRepoConfig,
  savePythonRepoConfig,
} from "../../client/python-repo-config";
import { t } from "../../i18n";
import { useApp } from "../../state";

const MAX_PREVIEW_BYTES = 262144;
const utf8Fatal = new TextDecoder("utf-8", { fatal: true });

function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}

function shortDigest(value: string): string {
  return value.length > 12 ? value.slice(0, 12) : value;
}

function baseName(path: string): string {
  const parts = path.split("/");
  return parts[parts.length - 1] || "download";
}

function relativePath(path: string): string {
  return path.startsWith("/workspace/") ? path.slice("/workspace/".length) : path;
}

function triggerDownload(bytes: Uint8Array, filename: string, mime: string): void {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const blob = new Blob([copy], { type: mime });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  anchor.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export type BrowserSandboxView = "overview" | "workspace" | "python";

export function BrowserSandboxSettings({
  view = "overview",
}: {
  view?: BrowserSandboxView;
}) {
  const { state } = useApp();
  const owner = state.authSession?.principal?.owner ?? "";
  if (!owner) return null;
  if (view === "workspace") {
    return <WorkspaceFilesPanel apiBase={state.apiBase} owner={owner} />;
  }
  if (view === "python") {
    return <PythonEnvPanel apiBase={state.apiBase} owner={owner} />;
  }
  return <SandboxOverviewPanel apiBase={state.apiBase} owner={owner} />;
}

function SandboxOverviewPanel({
  apiBase,
  owner,
}: {
  apiBase: string;
  owner: string;
}) {
  const [stats, setStats] = useState<BrowserSandboxStats | null>(null);
  const [busy, setBusy] = useState(false);
  const [persisting, setPersisting] = useState(false);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const [confirmAction, setConfirmAction] = useState<"workspace" | "python" | "full" | null>(null);

  const wisp = readWispConfig();
  const networkMode = wisp
    ? `Wisp v${wisp.version}`
    : t("browserSandbox.networkBrowser");

  const refresh = useCallback(async () => {
    try {
      setStats(await readBrowserSandboxStats(apiBase, owner));
      setError("");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, [apiBase, owner]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const requestPersist = async () => {
    if (!navigator.storage?.persist) {
      setError(t("browserSandbox.persistUnsupported"));
      return;
    }
    setPersisting(true);
    setError("");
    setStatus("");
    try {
      const granted = await navigator.storage.persist();
      setStatus(
        t(granted ? "browserSandbox.persistGranted" : "browserSandbox.persistDenied"),
      );
      await refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setPersisting(false);
    }
  };

  const exportZip = async () => {
    setBusy(true);
    setError("");
    setStatus("");
    try {
      const bytes = await exportBrowserWorkspaceZip(apiBase, owner);
      triggerDownload(bytes, "microcrab-workspace.zip", "application/zip");
      setStatus(t("browserSandbox.exportDone"));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  const runCleanup = async (action: "workspace" | "python" | "full") => {
    setBusy(true);
    setError("");
    setStatus("");
    try {
      await runBrowserSandboxCleanup(apiBase, owner, action);
      setConfirmAction(null);
      setStatus(
        t(
          action === "workspace"
            ? "browserSandbox.clearedWorkspace"
            : action === "python"
              ? "browserSandbox.clearedPython"
              : "browserSandbox.clearedFull",
        ),
      );
      await refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="settings-card" data-testid="browser-sandbox-settings">
      <div className="settings-card-title">{t("browserSandbox.title")}</div>
      <div className="settings-input-hint">{t("browserSandbox.intro")}</div>
      <div className="settings-form-group">
        <div className="settings-row">
          <div className="settings-row-label">{t("browserSandbox.networkMode")}</div>
          <div className="settings-row-sub">{networkMode}</div>
        </div>
        <div className="settings-row">
          <div className="settings-row-label">{t("browserSandbox.workspaceSize")}</div>
          <div className="settings-row-sub">
            {stats
              ? t("browserSandbox.filesSummary", {
                  size: formatBytes(stats.workspaceBytes),
                  count: String(stats.workspaceCount),
                })
              : "—"}
          </div>
        </div>
        <div className="settings-row">
          <div className="settings-row-label">{t("browserSandbox.pythonSize")}</div>
          <div className="settings-row-sub">
            {stats
              ? t("browserSandbox.packagesSummary", {
                  size: formatBytes(stats.pyEnvBytes),
                  count: String(stats.pyEnvCount),
                })
              : "—"}
          </div>
        </div>
        <div className="settings-row">
          <div className="settings-row-label">{t("browserSandbox.originEstimate")}</div>
          <div className="settings-row-sub">
            {stats ? `${formatBytes(stats.usage)} / ${formatBytes(stats.quota)}` : "—"}
          </div>
        </div>
        <div className="settings-row">
          <div className="settings-row-label">{t("browserSandbox.persistence")}</div>
          <div className="settings-row-sub">
            {stats?.persisted === true
              ? t("browserSandbox.persistedYes")
              : stats?.persisted === false
                ? t("browserSandbox.persistedNo")
                : "—"}
          </div>
        </div>
        {error && (
          <p role="alert" className="settings-field-error">
            {error}
          </p>
        )}
        {status && (
          <div className="settings-feedback-banner" data-tone="success" role="status">
            {status}
          </div>
        )}
        <div className="settings-actions-row">
          <button type="button" className="ghost-btn" disabled={busy} onClick={() => void refresh()}>
            {t("browserSandbox.refresh")}
          </button>
          <button
            type="button"
            className="ghost-btn"
            disabled={busy || persisting}
            onClick={() => void requestPersist()}
          >
            {t("browserSandbox.requestPersist")}
          </button>
          <button type="button" className="ghost-btn" disabled={busy} onClick={() => void exportZip()}>
            {t("browserSandbox.exportZip")}
          </button>
        </div>
        <div className="settings-actions-row">
          <button
            type="button"
            className="ghost-btn"
            disabled={busy}
            onClick={() => setConfirmAction("workspace")}
          >
            {t("browserSandbox.clearWorkspace")}
          </button>
          <button
            type="button"
            className="ghost-btn"
            disabled={busy}
            onClick={() => setConfirmAction("python")}
          >
            {t("browserSandbox.resetPython")}
          </button>
          <button
            type="button"
            className="ghost-btn"
            disabled={busy}
            onClick={() => setConfirmAction("full")}
          >
            {t("browserSandbox.fullReset")}
          </button>
        </div>
        {confirmAction && (
          <div className="settings-tip-box" role="alertdialog" aria-label={t("browserSandbox.confirmTitle")}>
            <div className="tip-content">
              {t(
                confirmAction === "workspace"
                  ? "browserSandbox.confirmWorkspace"
                  : confirmAction === "python"
                    ? "browserSandbox.confirmPython"
                    : "browserSandbox.confirmFull",
              )}
            </div>
            <div className="settings-actions-row">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => void runCleanup(confirmAction)}
              >
                {t("browserSandbox.confirm")}
              </button>
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => setConfirmAction(null)}
              >
                {t("browserSandbox.cancel")}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

interface FilePreviewState {
  path: string;
  size: number;
  version: string;
  text: string | null;
}

function WorkspaceFilesPanel({
  apiBase,
  owner,
}: {
  apiBase: string;
  owner: string;
}) {
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [entries, setEntries] = useState<BrowserWorkspaceEntry[]>([]);
  const [filter, setFilter] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const [preview, setPreview] = useState<FilePreviewState | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const listing = await listBrowserWorkspaceEntries(apiBase, owner);
      setEntries(listing.entries);
      setError("");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, [apiBase, owner]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const needle = filter.trim().toLowerCase();
  const visible = needle
    ? entries.filter((entry) => relativePath(entry.path).toLowerCase().includes(needle))
    : entries;

  const handleUpload = async (files: FileList | null) => {
    if (!files || files.length === 0) return;
    setBusy(true);
    setError("");
    setStatus("");
    try {
      let uploaded = 0;
      for (const file of Array.from(files)) {
        const sanitized = file.name.replace(/[/\\]/g, "").trim();
        if (!sanitized || sanitized === "." || sanitized === "..") {
          throw Error(t("browserSandbox.workspaceUploadInvalid", { name: file.name }));
        }
        const buffer = new Uint8Array(await file.arrayBuffer());
        await uploadBrowserWorkspaceFile(apiBase, owner, `/workspace/${sanitized}`, buffer);
        uploaded++;
      }
      setStatus(t("browserSandbox.workspaceUploaded", { count: String(uploaded) }));
      await refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
      if (fileInputRef.current) fileInputRef.current.value = "";
    }
  };

  const handlePreview = async (path: string) => {
    setBusy(true);
    setError("");
    try {
      const file = await readBrowserWorkspaceFile(apiBase, owner, path);
      if (!file) {
        setError(t("browserSandbox.workspaceNotFound"));
        await refresh();
        return;
      }
      let text: string | null = null;
      if (file.data.byteLength <= MAX_PREVIEW_BYTES) {
        try {
          text = utf8Fatal.decode(file.data);
        } catch {
          text = null;
        }
      }
      setPreview({
        path: file.path,
        size: file.data.byteLength,
        version: file.version,
        text,
      });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  const handleDownload = async (path: string) => {
    setBusy(true);
    setError("");
    try {
      const file = await readBrowserWorkspaceFile(apiBase, owner, path);
      if (!file) {
        setError(t("browserSandbox.workspaceNotFound"));
        await refresh();
        return;
      }
      triggerDownload(file.data, baseName(path), "application/octet-stream");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  const handleDelete = async (path: string) => {
    setBusy(true);
    setError("");
    setStatus("");
    try {
      await deleteBrowserWorkspaceEntry(apiBase, owner, path);
      setConfirmDelete(null);
      if (preview && (preview.path === path || preview.path.startsWith(`${path}/`))) {
        setPreview(null);
      }
      setStatus(t("browserSandbox.workspaceDeleted", { path: relativePath(path) }));
      await refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="settings-card" data-testid="browser-sandbox-workspace">
      <div className="settings-card-title">{t("browserSandbox.tab.workspace")}</div>
      <div className="settings-input-hint">{t("browserSandbox.workspaceIntro")}</div>
      <div className="settings-form-group">
        <div className="sandbox-toolbar">
          <input
            type="search"
            className="settings-input sandbox-filter-input"
            data-testid="sandbox-workspace-filter"
            placeholder={t("browserSandbox.workspaceFilter")}
            aria-label={t("browserSandbox.workspaceFilter")}
            value={filter}
            onChange={(event) => setFilter(event.target.value)}
          />
          <input
            ref={fileInputRef}
            type="file"
            multiple
            hidden
            data-testid="sandbox-workspace-file-input"
            onChange={(event) => void handleUpload(event.target.files)}
          />
          <button
            type="button"
            className="ghost-btn"
            data-testid="sandbox-workspace-upload"
            disabled={busy}
            onClick={() => fileInputRef.current?.click()}
          >
            {busy ? t("browserSandbox.workspaceUploading") : t("browserSandbox.workspaceUpload")}
          </button>
          <button type="button" className="ghost-btn" disabled={busy} onClick={() => void refresh()}>
            {t("browserSandbox.refresh")}
          </button>
        </div>
        {error && (
          <p role="alert" className="settings-field-error">
            {error}
          </p>
        )}
        {status && (
          <div className="settings-feedback-banner" data-tone="success" role="status">
            {status}
          </div>
        )}
        {visible.length === 0 ? (
          <div className="sandbox-empty">
            {entries.length === 0
              ? t("browserSandbox.workspaceEmpty")
              : t("browserSandbox.workspaceNoMatch")}
          </div>
        ) : (
          <div className="sandbox-entry-list" data-testid="sandbox-workspace-list">
            {visible.map((entry) => (
              <div className="sandbox-entry-row" key={entry.path}>
                <div className="sandbox-entry-info">
                  <div className="sandbox-entry-path">{relativePath(entry.path)}</div>
                  <div className="sandbox-entry-meta">
                    {entry.kind === "directory" && (
                      <span className="badge">{t("browserSandbox.workspaceDir")}</span>
                    )}
                    <span>{formatBytes(entry.size)}</span>
                    <span className="mono">{shortDigest(entry.version)}</span>
                  </div>
                </div>
                <div className="sandbox-entry-actions">
                  {entry.kind === "file" && (
                    <>
                      <button
                        type="button"
                        className="ghost-btn"
                        disabled={busy}
                        onClick={() => void handlePreview(entry.path)}
                      >
                        {t("browserSandbox.workspacePreview")}
                      </button>
                      <button
                        type="button"
                        className="ghost-btn"
                        disabled={busy}
                        onClick={() => void handleDownload(entry.path)}
                      >
                        {t("browserSandbox.workspaceDownload")}
                      </button>
                    </>
                  )}
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={busy}
                    onClick={() => setConfirmDelete(entry.path)}
                  >
                    {t("browserSandbox.workspaceDelete")}
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
        {confirmDelete && (
          <div
            className="settings-tip-box"
            role="alertdialog"
            aria-label={t("browserSandbox.workspaceConfirmDeleteTitle")}
          >
            <div className="tip-content">
              {t("browserSandbox.workspaceConfirmDelete", {
                path: relativePath(confirmDelete),
              })}
            </div>
            <div className="settings-actions-row">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => void handleDelete(confirmDelete)}
              >
                {t("browserSandbox.confirm")}
              </button>
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => setConfirmDelete(null)}
              >
                {t("browserSandbox.cancel")}
              </button>
            </div>
          </div>
        )}
        {preview && (
          <div className="sandbox-preview-box" data-testid="sandbox-workspace-preview">
            <div className="sandbox-preview-head">
              <div className="sandbox-entry-path">
                {relativePath(preview.path)} · {formatBytes(preview.size)}
              </div>
              <div className="sandbox-entry-actions">
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={busy}
                  onClick={() => void handleDownload(preview.path)}
                >
                  {t("browserSandbox.workspaceDownload")}
                </button>
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={() => setPreview(null)}
                >
                  {t("browserSandbox.workspacePreviewClose")}
                </button>
              </div>
            </div>
            {preview.text !== null ? (
              <pre className="sandbox-preview-pre">{preview.text}</pre>
            ) : (
              <div className="sandbox-empty">{t("browserSandbox.workspacePreviewBinary")}</div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}

function PythonEnvPanel({
  apiBase,
  owner,
}: {
  apiBase: string;
  owner: string;
}) {
  const [listing, setListing] = useState<BrowserPyEnvListing | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const [confirmReset, setConfirmReset] = useState(false);
  const [initialRepo] = useState(readPythonRepoConfig);
  const [pyodideBaseUrl, setPyodideBaseUrl] = useState(initialRepo.pyodideBaseUrl);
  const [lockfileUrl, setLockfileUrl] = useState(initialRepo.lockfileUrl ?? "");
  const [pypiIndexUrl, setPypiIndexUrl] = useState(initialRepo.pypiIndexUrl);
  const [repoError, setRepoError] = useState("");
  const [repoStatus, setRepoStatus] = useState("");

  const refresh = useCallback(async () => {
    try {
      setListing(await listBrowserPyEnv(apiBase, owner));
      setError("");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, [apiBase, owner]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const handleSaveRepo = () => {
    setRepoError("");
    setRepoStatus("");
    try {
      const saved = savePythonRepoConfig({
        pyodideBaseUrl,
        lockfileUrl: lockfileUrl.trim() || null,
        pypiIndexUrl,
      });
      setPyodideBaseUrl(saved.pyodideBaseUrl);
      setLockfileUrl(saved.lockfileUrl ?? "");
      setPypiIndexUrl(saved.pypiIndexUrl);
      setRepoStatus(t("browserSandbox.repoSaved"));
    } catch (cause) {
      setRepoError(cause instanceof Error ? cause.message : String(cause));
    }
  };

  const handleResetRepo = () => {
    const defaults = resetPythonRepoConfig();
    setPyodideBaseUrl(defaults.pyodideBaseUrl);
    setLockfileUrl("");
    setPypiIndexUrl(defaults.pypiIndexUrl);
    setRepoError("");
    setRepoStatus(t("browserSandbox.repoResetDone"));
  };

  const handleReset = async () => {
    setBusy(true);
    setError("");
    setStatus("");
    try {
      await runBrowserSandboxCleanup(apiBase, owner, "python");
      setConfirmReset(false);
      setStatus(t("browserSandbox.clearedPython"));
      await refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="settings-card" data-testid="browser-sandbox-python">
      <div className="settings-card-title">{t("browserSandbox.tab.python")}</div>
      <div className="settings-input-hint">{t("browserSandbox.pythonIntro")}</div>
      <div className="settings-form-group">
        <div className="settings-row">
          <div className="settings-row-label">{t("browserSandbox.repoTitle")}</div>
          <div className="settings-row-sub">{t("browserSandbox.repoHint")}</div>
        </div>
        <label className="settings-field">
          <span className="settings-row-label">{t("browserSandbox.repoPyodideUrl")}</span>
          <input
            type="url"
            className="settings-input"
            data-testid="python-repo-pyodide-url"
            placeholder={DEFAULT_PYODIDE_BASE_URL}
            value={pyodideBaseUrl}
            onChange={(event) => {
              setPyodideBaseUrl(event.target.value);
              setRepoError("");
              setRepoStatus("");
            }}
          />
        </label>
        <label className="settings-field">
          <span className="settings-row-label">{t("browserSandbox.repoLockfileUrl")}</span>
          <input
            type="url"
            className="settings-input"
            data-testid="python-repo-lockfile-url"
            placeholder={t("browserSandbox.repoLockfilePlaceholder")}
            value={lockfileUrl}
            onChange={(event) => {
              setLockfileUrl(event.target.value);
              setRepoError("");
              setRepoStatus("");
            }}
          />
        </label>
        <label className="settings-field">
          <span className="settings-row-label">{t("browserSandbox.repoPypiUrl")}</span>
          <input
            type="url"
            className="settings-input"
            data-testid="python-repo-pypi-url"
            placeholder={DEFAULT_PYPI_INDEX_URL}
            value={pypiIndexUrl}
            onChange={(event) => {
              setPypiIndexUrl(event.target.value);
              setRepoError("");
              setRepoStatus("");
            }}
          />
        </label>
        {repoError && (
          <p role="alert" className="settings-field-error">
            {repoError}
          </p>
        )}
        {repoStatus && (
          <div className="settings-feedback-banner" data-tone="success" role="status">
            {repoStatus}
          </div>
        )}
        <div className="settings-actions-row">
          <button
            type="button"
            className="ghost-btn"
            data-testid="python-repo-save"
            onClick={handleSaveRepo}
          >
            {t("browserSandbox.repoSave")}
          </button>
          <button
            type="button"
            className="ghost-btn"
            data-testid="python-repo-reset"
            onClick={handleResetRepo}
          >
            {t("browserSandbox.repoReset")}
          </button>
        </div>
        <div className="settings-row">
          <div className="settings-row-label">{t("browserSandbox.pythonGeneration")}</div>
          <div className="settings-row-sub mono">{listing ? String(listing.generation) : "—"}</div>
        </div>
        <div className="settings-row">
          <div className="settings-row-label">{t("browserSandbox.pythonSize")}</div>
          <div className="settings-row-sub">
            {listing
              ? t("browserSandbox.packagesSummary", {
                  size: formatBytes(listing.bytes),
                  count: String(listing.count),
                })
              : "—"}
          </div>
        </div>
        {error && (
          <p role="alert" className="settings-field-error">
            {error}
          </p>
        )}
        {status && (
          <div className="settings-feedback-banner" data-tone="success" role="status">
            {status}
          </div>
        )}
        <div className="settings-actions-row">
          <button type="button" className="ghost-btn" disabled={busy} onClick={() => void refresh()}>
            {t("browserSandbox.refresh")}
          </button>
          <button
            type="button"
            className="ghost-btn"
            disabled={busy}
            onClick={() => setConfirmReset(true)}
          >
            {t("browserSandbox.resetPython")}
          </button>
        </div>
        {confirmReset && (
          <div className="settings-tip-box" role="alertdialog" aria-label={t("browserSandbox.confirmTitle")}>
            <div className="tip-content">{t("browserSandbox.confirmPython")}</div>
            <div className="settings-actions-row">
              <button type="button" className="ghost-btn" disabled={busy} onClick={() => void handleReset()}>
                {t("browserSandbox.confirm")}
              </button>
              <button type="button" className="ghost-btn" disabled={busy} onClick={() => setConfirmReset(false)}>
                {t("browserSandbox.cancel")}
              </button>
            </div>
          </div>
        )}
        {listing && listing.packages.length === 0 ? (
          <div className="sandbox-empty">{t("browserSandbox.pythonEmpty")}</div>
        ) : listing ? (
          <div className="sandbox-entry-list" data-testid="sandbox-python-list">
            {listing.packages.map((pkg) => (
              <div className="sandbox-entry-row" key={pkg.name}>
                <div className="sandbox-entry-info">
                  <div className="sandbox-entry-path">
                    {pkg.name}=={pkg.version}
                  </div>
                  <div className="sandbox-entry-meta">
                    {pkg.kind === "shared_library" && (
                      <span className="badge">{t("browserSandbox.pythonSharedLib")}</span>
                    )}
                    <span>{pkg.abi || "py3-none-any"}</span>
                    <span>{formatBytes(pkg.size)}</span>
                    <span className="mono">{shortDigest(pkg.sha256)}</span>
                  </div>
                </div>
              </div>
            ))}
          </div>
        ) : null}
      </div>
    </div>
  );
}
