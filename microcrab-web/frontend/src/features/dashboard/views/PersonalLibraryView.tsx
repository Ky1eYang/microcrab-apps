import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  formatLibraryBytes,
  isRasterLibraryMime,
  libraryContentPath,
  sourceKindLabel,
  type PersonalLibraryObject,
  type PersonalLibraryQuota,
  type PersonalLibraryShortcutTarget,
} from "../../../client/library";
import { t } from "../../../i18n";
import { useApp, useAppStore } from "../../../state";
import { ModalContainer } from "../components/ModalContainer";
import { StorageQuotaBar } from "../components/StorageQuotaBar";

type FilterKind = "all" | "local_blob" | "shortcut" | "current_session";

export const PersonalLibraryView: React.FC<{ refreshSignal?: number }> = ({
  refreshSignal = 0,
}) => {
  const { state, dispatch } = useApp();
  const store = useAppStore();
  const api = store.api;
  const userId = state.authSession?.authenticated
    ? state.authSession.principal?.owner
    : undefined;
  const activeProjectId =
    state.sessions.find((s) => s.id === state.sessionId)?.projectID ??
    state.draftWorkspace.projectId ??
    undefined;

  const [items, setItems] = useState<PersonalLibraryObject[]>([]);
  const [quota, setQuota] = useState<PersonalLibraryQuota | null>(null);
  const [loading, setLoading] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [search, setSearch] = useState("");
  const [filterKind, setFilterKind] = useState<FilterKind>("all");

  // Upload state
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [uploadTitle, setUploadTitle] = useState("");
  const [mountOnUpload, setMountOnUpload] = useState(true);
  const [uploading, setUploading] = useState(false);

  // Shortcut creation modal/panel
  const [showShortcutForm, setShowShortcutForm] = useState(false);
  const [shortcutType, setShortcutType] =
    useState<PersonalLibraryShortcutTarget["type"]>("public_https");
  const [shortcutTitle, setShortcutTitle] = useState("");
  const [shortcutPath, setShortcutPath] = useState("");
  const [shortcutRoot, setShortcutRoot] = useState(".");
  const [shortcutPattern, setShortcutPattern] = useState("");
  const [shortcutUrl, setShortcutUrl] = useState("");
  const [shortcutMountSession, setShortcutMountSession] = useState(true);

  // Inline rename + preview + mount targets
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editingTitle, setEditingTitle] = useState("");
  const [previewItem, setPreviewItem] = useState<PersonalLibraryObject | null>(
    null,
  );
  const [previewText, setPreviewText] = useState<string | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [mountSessionChoice, setMountSessionChoice] = useState<
    Record<string, string>
  >({});
  const [mountProjectChoice, setMountProjectChoice] = useState<
    Record<string, string>
  >({});

  const load = async () => {
    if (!userId) return;
    setLoading(true);
    setError("");
    try {
      const response = await api.libraryList(userId);
      setItems(response.items);
      setQuota(response.quota);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, [userId, refreshSignal]);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return items.filter((item) => {
      if (filterKind === "local_blob" && item.source.kind !== "local_blob") {
        return false;
      }
      if (filterKind === "shortcut" && item.source.kind !== "shortcut") {
        return false;
      }
      if (
        filterKind === "current_session" &&
        (!state.sessionId || !item.mounted_sessions.includes(state.sessionId))
      ) {
        return false;
      }
      if (!q) return true;
      return (
        item.title.toLowerCase().includes(q) ||
        item.id.toLowerCase().includes(q) ||
        item.media_type.toLowerCase().includes(q) ||
        item.source_kind.toLowerCase().includes(q)
      );
    });
  }, [items, search, filterKind, state.sessionId]);

  const toast = (text: string, kind: "info" | "warn" = "info") => {
    setNotice(text);
    void dispatch({ type: "ShowToast", text, kind });
  };

  const handleUpload = async (files: FileList | null) => {
    const file = files?.[0];
    if (!file || !userId) return;
    setUploading(true);
    setError("");
    try {
      const created = await api.libraryUpload(userId, file, {
        title: uploadTitle.trim() || file.name,
        mountSessionId:
          mountOnUpload && state.sessionId ? state.sessionId : undefined,
        operationId: crypto.randomUUID(),
      });
      setUploadTitle("");
      if (fileInputRef.current) fileInputRef.current.value = "";
      toast(
        t("personalLibrary.toast.uploaded", {
          title: created.title,
          id: created.id,
        }),
      );
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setUploading(false);
    }
  };

  const handleCreateShortcut = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!userId) return;
    setError("");
    let target: PersonalLibraryShortcutTarget;
    if (shortcutType === "host_path") {
      if (!shortcutPath.trim()) {
        setError(t("personalLibrary.error.enterPath"));
        return;
      }
      target = {
        type: "host_path",
        path: shortcutPath.trim(),
        ...(activeProjectId ? { project_id: activeProjectId } : {}),
      };
    } else if (shortcutType === "host_glob") {
      if (!shortcutPattern.trim()) {
        setError(t("personalLibrary.error.enterPattern"));
        return;
      }
      target = {
        type: "host_glob",
        root: shortcutRoot.trim() || ".",
        pattern: shortcutPattern.trim(),
        ...(activeProjectId ? { project_id: activeProjectId } : {}),
      };
    } else if (shortcutType === "directory_url") {
      if (!shortcutUrl.trim()) {
        setError(t("personalLibrary.error.enterDirUrl"));
        return;
      }
      target = { type: "directory_url", url: shortcutUrl.trim() };
    } else {
      if (!shortcutUrl.trim()) {
        setError(t("personalLibrary.error.enterPublicUrl"));
        return;
      }
      target = { type: "public_https", url: shortcutUrl.trim() };
    }

    try {
      setUploading(true);
      const created = await api.libraryCreateJson(userId, {
        operation_id: crypto.randomUUID(),
        title: shortcutTitle.trim() || undefined,
        target,
        mount_session_id:
          shortcutMountSession && state.sessionId ? state.sessionId : undefined,
      });
      setShortcutTitle("");
      setShortcutPath("");
      setShortcutPattern("");
      setShortcutUrl("");
      setShowShortcutForm(false);
      toast(
        t("personalLibrary.toast.shortcutAdded", {
          title: created.title,
          id: created.id,
        }),
      );
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setUploading(false);
    }
  };

  const handleDelete = async (item: PersonalLibraryObject) => {
    if (!userId) return;
    setBusyId(item.id);
    setError("");
    try {
      const res = await api.libraryDelete(userId, item.id, crypto.randomUUID());
      setQuota(res.quota);
      setItems((prev) => prev.filter((row) => row.id !== item.id));
      if (previewItem?.id === item.id) setPreviewItem(null);
      toast(t("personalLibrary.toast.deleted", { title: item.title }));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleRename = async (item: PersonalLibraryObject) => {
    if (!userId || !editingTitle.trim()) return;
    setBusyId(item.id);
    setError("");
    try {
      const updated = await api.libraryUpdate(userId, item.id, {
        operation_id: crypto.randomUUID(),
        expected_revision: item.revision,
        title: editingTitle.trim(),
      });
      setItems((prev) =>
        prev.map((row) => (row.id === item.id ? updated : row)),
      );
      setEditingId(null);
      toast(t("personalLibrary.toast.renamed", { title: updated.title }));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleMountSession = async (
    item: PersonalLibraryObject,
    sessionId: string,
    mount: boolean,
  ) => {
    if (!userId || !sessionId) return;
    setBusyId(item.id);
    setError("");
    try {
      const updated = await api.libraryMountSession(
        userId,
        item.id,
        sessionId,
        mount,
        crypto.randomUUID(),
      );
      setItems((prev) =>
        prev.map((row) => (row.id === item.id ? updated : row)),
      );
      toast(
        t(
          mount
            ? "personalLibrary.toast.mountedSession"
            : "personalLibrary.toast.unmountedSession",
          { sessionId: sessionId.slice(0, 8) },
        ),
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleMountProject = async (
    item: PersonalLibraryObject,
    projectId: string,
    mount: boolean,
  ) => {
    if (!userId || !projectId) return;
    setBusyId(item.id);
    setError("");
    try {
      const updated = await api.libraryMountProject(
        userId,
        item.id,
        projectId,
        mount,
        crypto.randomUUID(),
      );
      setItems((prev) =>
        prev.map((row) => (row.id === item.id ? updated : row)),
      );
      toast(
        t(
          mount
            ? "personalLibrary.toast.mountedProject"
            : "personalLibrary.toast.unmountedProject",
          { projectId },
        ),
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const openPreview = async (item: PersonalLibraryObject) => {
    if (!userId) return;
    setPreviewItem(item);
    setPreviewText(null);
    if (isRasterLibraryMime(item.media_type)) return;
    if (
      item.source_kind === "shortcut_host_glob" ||
      item.source_kind === "shortcut_directory_url"
    ) {
      setPreviewText(t("personalLibrary.preview.expandHint"));
      return;
    }
    if (
      item.media_type.startsWith("text/") ||
      item.media_type === "application/json"
    ) {
      setPreviewLoading(true);
      try {
        const blob = await api.libraryReadBlob(userId, item.id, {
          sessionId: item.mounted_sessions[0] ?? state.sessionId ?? undefined,
          projectId: item.mounted_projects[0] ?? activeProjectId,
        });
        setPreviewText(await blob.text());
      } catch (err) {
        setPreviewText(
          t("personalLibrary.error.readFailed", {
            reason: err instanceof Error ? err.message : String(err),
          }),
        );
      } finally {
        setPreviewLoading(false);
      }
    }
  };

  const copyRefText = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast(t("personalLibrary.toast.copiedLabel", { label }));
    } catch {
      toast(t("personalLibrary.toast.copyFailed"), "warn");
    }
  };

  const counts = useMemo(() => {
    let blobs = 0;
    let shortcuts = 0;
    let mounted = 0;
    for (const item of items) {
      if (item.source.kind === "local_blob") blobs++;
      else shortcuts++;
      if (state.sessionId && item.mounted_sessions.includes(state.sessionId)) {
        mounted++;
      }
    }
    return { all: items.length, blobs, shortcuts, mounted };
  }, [items, state.sessionId]);

  const hasActiveFilters = search.trim() !== "" || filterKind !== "all";

  if (!userId) {
    return (
      <div className="sb-view-container">
        <div className="sb-empty-state">
          <p className="sb-empty-title">{t("personalLibrary.auth.title")}</p>
          <p className="sb-empty-desc">{t("personalLibrary.auth.desc")}</p>
        </div>
      </div>
    );
  }

  return (
    <div
      className="sb-view-container space-y-4"
      data-testid="personal-library-view"
    >
      {/* Header & Quota Card */}
      <div className="sb-card p-5 space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="space-y-1 min-w-0">
            <h2 className="text-base font-semibold text-white">
              {t("personalLibrary.header.title")}
            </h2>
            <p className="text-xs text-neutral-400">
              {t("personalLibrary.header.desc")}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2 shrink-0">
            <button
              type="button"
              className="sb-btn sb-btn-secondary"
              onClick={() => setShowShortcutForm((v) => !v)}
            >
              {t(
                showShortcutForm
                  ? "personalLibrary.actions.collapseShortcut"
                  : "personalLibrary.actions.addShortcut",
              )}
            </button>
            <label className="sb-btn sb-btn-primary cursor-pointer">
              <input
                ref={fileInputRef}
                type="file"
                className="hidden"
                disabled={uploading}
                onChange={(e) => void handleUpload(e.target.files)}
              />
              {t(
                uploading
                  ? "personalLibrary.actions.uploading"
                  : "personalLibrary.actions.uploadFile",
              )}
            </label>
          </div>
        </div>

        {/* Segmented Unified Quota Meter */}
        {quota && <StorageQuotaBar quota={quota} showEntries />}

        {/* Upload Metadata Options */}
        <div className="flex flex-wrap items-center gap-3 pt-1">
          <input
            type="text"
            className="sb-input flex-1 min-w-[200px]"
            placeholder={t("personalLibrary.upload.titlePlaceholder")}
            value={uploadTitle}
            onChange={(e) => setUploadTitle(e.target.value)}
          />
          {state.sessionId && (
            <label className="sb-tag-pill cursor-pointer select-none">
              <input
                type="checkbox"
                className="accent-ink"
                checked={mountOnUpload}
                onChange={(e) => setMountOnUpload(e.target.checked)}
              />
              <span>
                {t("personalLibrary.upload.mountCurrentSession", {
                  sessionId: state.sessionId.slice(0, 8),
                })}
              </span>
            </label>
          )}
        </div>
      </div>

      {/* Shortcut Creation Drawer Card */}
      {showShortcutForm && (
        <form
          className="sb-card p-5 space-y-3.5"
          onSubmit={(e) => void handleCreateShortcut(e)}
        >
          <div className="flex items-center justify-between gap-2">
            <div className="text-sm font-semibold text-neutral-200">
              {t("personalLibrary.shortcut.title")}
            </div>
            <span className="sb-tag-pill">
              {t("personalLibrary.shortcut.noByteQuota")}
            </span>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
            <select
              className="sb-select"
              value={shortcutType}
              onChange={(e) =>
                setShortcutType(
                  e.target.value as PersonalLibraryShortcutTarget["type"],
                )
              }
            >
              <option value="public_https">
                {t("personalLibrary.shortcut.type.publicHttps")}
              </option>
              <option value="host_path">
                {t("personalLibrary.shortcut.type.hostPath")}
              </option>
              <option value="host_glob">
                {t("personalLibrary.shortcut.type.hostGlob")}
              </option>
              <option value="directory_url">
                {t("personalLibrary.shortcut.type.directoryUrl")}
              </option>
            </select>
            <input
              type="text"
              className="sb-input"
              placeholder={t("personalLibrary.shortcut.titlePlaceholder")}
              value={shortcutTitle}
              onChange={(e) => setShortcutTitle(e.target.value)}
            />
          </div>
          {shortcutType === "host_path" && (
            <input
              type="text"
              className="sb-input w-full font-mono"
              placeholder={t("personalLibrary.shortcut.pathPlaceholder")}
              value={shortcutPath}
              onChange={(e) => setShortcutPath(e.target.value)}
            />
          )}
          {shortcutType === "host_glob" && (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              <input
                type="text"
                className="sb-input font-mono"
                placeholder={t("personalLibrary.shortcut.rootPlaceholder")}
                value={shortcutRoot}
                onChange={(e) => setShortcutRoot(e.target.value)}
              />
              <input
                type="text"
                className="sb-input font-mono"
                placeholder={t("personalLibrary.shortcut.patternPlaceholder")}
                value={shortcutPattern}
                onChange={(e) => setShortcutPattern(e.target.value)}
              />
            </div>
          )}
          {(shortcutType === "public_https" ||
            shortcutType === "directory_url") && (
            <input
              type="url"
              className="sb-input w-full font-mono"
              placeholder={t(
                shortcutType === "directory_url"
                  ? "project.settings.refs.dirUrlPlaceholder"
                  : "project.settings.refs.urlPlaceholder",
              )}
              value={shortcutUrl}
              onChange={(e) => setShortcutUrl(e.target.value)}
            />
          )}
          <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
            {state.sessionId ? (
              <label className="flex items-center gap-2 cursor-pointer text-xs text-neutral-300">
                <input
                  type="checkbox"
                  className="accent-ink"
                  checked={shortcutMountSession}
                  onChange={(e) => setShortcutMountSession(e.target.checked)}
                />
                <span>{t("personalLibrary.shortcut.mountCurrentSession")}</span>
              </label>
            ) : (
              <span />
            )}
            <div className="flex items-center gap-2">
              <button
                type="button"
                className="sb-btn sb-btn-ghost sb-btn-sm"
                onClick={() => setShowShortcutForm(false)}
              >
                {t("personalLibrary.shortcut.cancel")}
              </button>
              <button
                type="submit"
                className="sb-btn sb-btn-primary sb-btn-sm"
                disabled={uploading}
              >
                {t("personalLibrary.shortcut.create")}
              </button>
            </div>
          </div>
        </form>
      )}

      {error && (
        <div
          role="alert"
          className="sb-card p-3.5 border border-rose-500/20 bg-rose-500/10 text-rose-400 text-xs"
        >
          {error}
        </div>
      )}
      {notice && !error && (
        <div role="status" className="sb-toast-inline">
          {notice}
        </div>
      )}

      {/* Modern Command Search & Segmented Filter Toolbar */}
      <search aria-label={t("personalLibrary.filter.sectionAria")}>
        <div className="sb-toolbar">
          <div className="sb-search-wrap">
            <svg
              className="sb-search-icon"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              aria-hidden="true"
            >
              <circle cx="11" cy="11" r="8" />
              <path d="m21 21-4.3-4.3" />
            </svg>
            <input
              type="search"
              className="sb-input"
              aria-label={t("personalLibrary.filter.searchAria")}
              placeholder={t("personalLibrary.filter.searchPlaceholder")}
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            {search && (
              <button
                type="button"
                className="sb-search-clear"
                aria-label={t("personalLibrary.filter.clearSearch")}
                onClick={() => setSearch("")}
              >
                ×
              </button>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-2.5">
            <div
              className="sb-filter-pills"
              role="group"
              aria-label={t("personalLibrary.filter.sourceGroupAria")}
            >
              <button
                type="button"
                className="sb-filter-pill"
                aria-pressed={filterKind === "all"}
                onClick={() => setFilterKind("all")}
              >
                <span>{t("personalLibrary.filter.all")}</span>
                <span className="sb-pill-count">{counts.all}</span>
              </button>
              <button
                type="button"
                className="sb-filter-pill"
                aria-pressed={filterKind === "local_blob"}
                onClick={() => setFilterKind("local_blob")}
              >
                <span>{t("personalLibrary.filter.localBlob")}</span>
                <span className="sb-pill-count">{counts.blobs}</span>
              </button>
              <button
                type="button"
                className="sb-filter-pill"
                aria-pressed={filterKind === "shortcut"}
                onClick={() => setFilterKind("shortcut")}
              >
                <span>{t("personalLibrary.filter.shortcut")}</span>
                <span className="sb-pill-count">{counts.shortcuts}</span>
              </button>
              {state.sessionId && (
                <button
                  type="button"
                  className="sb-filter-pill"
                  aria-pressed={filterKind === "current_session"}
                  onClick={() => setFilterKind("current_session")}
                >
                  <span>{t("personalLibrary.filter.currentSession")}</span>
                  <span className="sb-pill-count">{counts.mounted}</span>
                </button>
              )}
            </div>

            <button
              type="button"
              className="sb-btn sb-btn-ghost sb-btn-sm"
              disabled={loading}
              onClick={() => void load()}
            >
              {t(
                loading
                  ? "personalLibrary.actions.loading"
                  : "personalLibrary.actions.refresh",
              )}
            </button>
          </div>
        </div>
      </search>

      {/* Library Items / Modern Empty States */}
      <div className="space-y-3">
        {loading && items.length === 0 ? (
          <div className="sb-card p-6 text-xs text-neutral-400" role="status">
            {t("personalLibrary.loading")}
          </div>
        ) : filtered.length === 0 ? (
          <div className="sb-empty-state" role="status">
            <div className="sb-empty-icon" aria-hidden="true">
              {hasActiveFilters ? (
                <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
                  <circle cx="11" cy="11" r="8" />
                  <path d="m21 21-4.3-4.3" />
                </svg>
              ) : (
                <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
                  <path d="M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H19a1 1 0 0 1 1 1v18a1 1 0 0 1-1 1H6.5a1 1 0 0 1 0-5H20" />
                </svg>
              )}
            </div>
            <h3 className="sb-empty-title">
              {t(
                hasActiveFilters
                  ? "personalLibrary.empty.filteredTitle"
                  : "personalLibrary.empty.emptyTitle",
              )}
            </h3>
            <p className="sb-empty-desc">
              {hasActiveFilters
                ? search.trim()
                  ? t("personalLibrary.empty.filteredSearchDesc", {
                      query: search.trim(),
                    })
                  : t("personalLibrary.empty.filteredSourceDesc")
                : t("personalLibrary.empty.emptyDesc")}
            </p>
            <div className="sb-empty-actions">
              {hasActiveFilters ? (
                <button
                  type="button"
                  className="sb-btn sb-btn-secondary"
                  onClick={() => {
                    setSearch("");
                    setFilterKind("all");
                  }}
                >
                  {t("personalLibrary.empty.resetFilters")}
                </button>
              ) : (
                <>
                  <button
                    type="button"
                    className="sb-btn sb-btn-primary"
                    onClick={() => fileInputRef.current?.click()}
                  >
                    {t("personalLibrary.empty.uploadFirst")}
                  </button>
                  <button
                    type="button"
                    className="sb-btn sb-btn-secondary"
                    onClick={() => setShowShortcutForm(true)}
                  >
                    {t("personalLibrary.actions.addShortcut")}
                  </button>
                </>
              )}
            </div>
          </div>
        ) : (
          filtered.map((item) => {
            const isRaster = isRasterLibraryMime(item.media_type);
            const selectedSess =
              mountSessionChoice[item.id] ?? state.sessionId ?? "";
            const selectedProj =
              mountProjectChoice[item.id] ?? activeProjectId ?? "";
            const busy = busyId === item.id;
            return (
              <div
                key={item.id}
                className="sb-card p-4 space-y-3"
                data-testid={`library-item-${item.id}`}
              >
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="flex items-start gap-3 min-w-0 flex-1">
                    <div className="sb-lib-icon-badge" aria-hidden="true">
                      {item.source.kind === "shortcut" ? (
                        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
                          <path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" />
                          <path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" />
                        </svg>
                      ) : isRaster ? (
                        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
                          <rect width="18" height="18" x="3" y="3" rx="2" />
                          <circle cx="9" cy="9" r="2" />
                          <path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21" />
                        </svg>
                      ) : (
                        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
                          <path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" />
                          <path d="M14 2v4a2 2 0 0 0 2 2h4" />
                        </svg>
                      )}
                    </div>

                    <div className="space-y-1.5 min-w-0 flex-1">
                      {editingId === item.id ? (
                        <div className="flex items-center gap-2">
                          <input
                            type="text"
                            className="sb-input flex-1"
                            value={editingTitle}
                            onChange={(e) => setEditingTitle(e.target.value)}
                          />
                          <button
                            type="button"
                            className="sb-btn sb-btn-primary sb-btn-sm"
                            disabled={busy}
                            onClick={() => void handleRename(item)}
                          >
                            {t("personalLibrary.item.save")}
                          </button>
                          <button
                            type="button"
                            className="sb-btn sb-btn-ghost sb-btn-sm"
                            onClick={() => setEditingId(null)}
                          >
                            {t("personalLibrary.item.cancel")}
                          </button>
                        </div>
                      ) : (
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="font-semibold text-white text-sm truncate">
                            {item.title}
                          </span>
                          <span className="sb-tag-pill">
                            {sourceKindLabel(item.source_kind)}
                          </span>
                          <span className="sb-tag-pill font-mono">
                            {item.media_type}
                          </span>
                          {item.byte_length !== undefined && (
                            <span className="sb-tag-pill font-mono">
                              {formatLibraryBytes(item.byte_length)}
                            </span>
                          )}
                        </div>
                      )}
                      <div className="flex flex-wrap items-center gap-2 text-[11px] text-neutral-400 font-mono">
                        <button
                          type="button"
                          className="hover:text-white transition-colors"
                          title={t("personalLibrary.item.copyId")}
                          onClick={() =>
                            void copyRefText(
                              item.id,
                              t("personalLibrary.item.objectIdLabel"),
                            )
                          }
                        >
                          ref:{item.id}
                        </button>
                        {item.source.kind === "shortcut" && (
                          <span className="truncate max-w-full">
                            ·{" "}
                            {"url" in item.source.target
                              ? item.source.target.url
                              : "path" in item.source.target
                                ? item.source.target.path
                                : `${item.source.target.root}/${item.source.target.pattern}`}
                          </span>
                        )}
                      </div>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5 shrink-0">
                    <button
                      type="button"
                      className="sb-btn sb-btn-secondary sb-btn-sm"
                      onClick={() => void openPreview(item)}
                    >
                      {t(
                        isRaster
                          ? "personalLibrary.item.previewImage"
                          : "personalLibrary.item.viewContent",
                      )}
                    </button>
                    <button
                      type="button"
                      className="sb-btn sb-btn-ghost sb-btn-sm"
                      onClick={() =>
                        void copyRefText(
                          isRaster
                            ? `![${item.title}](ref:${item.id})`
                            : `[${item.title}](ref:${item.id})`,
                          t("personalLibrary.item.markdownRefLinkLabel"),
                        )
                      }
                    >
                      {t("personalLibrary.item.copyRef")}
                    </button>
                    <button
                      type="button"
                      className="sb-btn sb-btn-ghost sb-btn-sm"
                      disabled={busy}
                      onClick={() => {
                        setEditingId(item.id);
                        setEditingTitle(item.title);
                      }}
                    >
                      {t("personalLibrary.item.rename")}
                    </button>
                    <button
                      type="button"
                      className="sb-btn sb-btn-danger sb-btn-sm"
                      disabled={busy}
                      onClick={() => void handleDelete(item)}
                    >
                      {t("personalLibrary.item.deleteRelease")}
                    </button>
                  </div>
                </div>

                {/* Mount Sharing Strip */}
                <div className="flex flex-wrap items-center gap-3 pt-2.5 border-t border-dash-line text-[11px]">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="text-neutral-400">
                      {t("personalLibrary.item.mountedSessions")}
                    </span>
                    {item.mounted_sessions.length === 0 ? (
                      <span className="text-neutral-500">
                        {t("personalLibrary.item.noMountedSessions")}
                      </span>
                    ) : (
                      item.mounted_sessions.map((sid) => {
                        const sessTitle =
                          state.sessions.find((s) => s.id === sid)?.title ||
                          sid.slice(0, 8);
                        return (
                          <span key={sid} className="sb-mount-chip">
                            {sessTitle}
                            <button
                              type="button"
                              title={t("personalLibrary.item.unmountSessionTitle")}
                              aria-label={t(
                                "personalLibrary.item.unmountSessionAria",
                                { title: sessTitle },
                              )}
                              disabled={busy}
                              onClick={() =>
                                void handleMountSession(item, sid, false)
                              }
                            >
                              ×
                            </button>
                          </span>
                        );
                      })
                    )}
                    {state.sessions.length > 0 && (
                      <span className="inline-flex items-center gap-1.5 ml-1">
                        <select
                          className="sb-select py-0.5 text-[11px]"
                          value={selectedSess}
                          onChange={(e) =>
                            setMountSessionChoice((prev) => ({
                              ...prev,
                              [item.id]: e.target.value,
                            }))
                          }
                        >
                          <option value="">
                            {t("personalLibrary.item.selectSessionOption")}
                          </option>
                          {state.sessions.map((s) => (
                            <option key={s.id} value={s.id}>
                              {s.title || s.id.slice(0, 10)}
                            </option>
                          ))}
                        </select>
                        <button
                          type="button"
                          className="sb-btn sb-btn-ghost sb-btn-sm"
                          disabled={busy || !selectedSess}
                          onClick={() =>
                            void handleMountSession(item, selectedSess, true)
                          }
                        >
                          {t("personalLibrary.item.mountToSession")}
                        </button>
                      </span>
                    )}
                  </div>

                  {state.projects.length > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-neutral-400">
                        {t("personalLibrary.item.mountedProjects")}
                      </span>
                      {item.mounted_projects.map((pid) => (
                        <span
                          key={pid}
                          className="sb-tag-pill sb-tag-pill-project"
                        >
                          {pid}
                          <button
                            type="button"
                            className="hover:text-white ml-0.5"
                            disabled={busy}
                            onClick={() =>
                              void handleMountProject(item, pid, false)
                            }
                          >
                            ×
                          </button>
                        </span>
                      ))}
                      <select
                        className="sb-select py-0.5 text-[11px]"
                        value={selectedProj}
                        onChange={(e) =>
                          setMountProjectChoice((prev) => ({
                            ...prev,
                            [item.id]: e.target.value,
                          }))
                        }
                      >
                        <option value="">
                          {t("personalLibrary.item.selectProjectOption")}
                        </option>
                        {state.projects.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.name || p.id}
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        className="sb-btn sb-btn-ghost sb-btn-sm"
                        disabled={busy || !selectedProj}
                        onClick={() =>
                          void handleMountProject(item, selectedProj, true)
                        }
                      >
                        {t("personalLibrary.item.mountToProject")}
                      </button>
                    </div>
                  )}
                </div>
              </div>
            );
          })
        )}
      </div>

      {/* Preview Native Dialog */}
      <ModalContainer
        isOpen={!!previewItem}
        onClose={() => setPreviewItem(null)}
        title={previewItem ? `${previewItem.title} (${previewItem.id})` : ""}
        maxWidth="max-w-3xl"
        footer={
          <button
            type="button"
            className="sb-btn sb-btn-secondary"
            onClick={() => setPreviewItem(null)}
          >
            {t("personalLibrary.preview.close")}
          </button>
        }
      >
        {previewItem && (
          <div>
            {isRasterLibraryMime(previewItem.media_type) ? (
              <img
                src={libraryContentPath(state.apiBase, userId, previewItem.id, {
                  sessionId:
                    previewItem.mounted_sessions[0] ??
                    state.sessionId ??
                    undefined,
                  projectId:
                    previewItem.mounted_projects[0] ?? activeProjectId,
                })}
                alt={previewItem.title}
                className="max-w-full max-h-[65vh] mx-auto rounded"
              />
            ) : previewLoading ? (
              <p className="text-xs text-neutral-400" role="status">
                {t("personalLibrary.preview.loading")}
              </p>
            ) : previewText !== null ? (
              <pre className="text-xs font-mono text-neutral-200 whitespace-pre-wrap break-all">
                {previewText}
              </pre>
            ) : (
              <div className="space-y-3 text-xs text-neutral-300">
                <p>
                  {t("personalLibrary.preview.binaryNotice", {
                    mediaType: previewItem.media_type,
                  })}
                </p>
                <a
                  href={libraryContentPath(
                    state.apiBase,
                    userId,
                    previewItem.id,
                    {
                      sessionId:
                        previewItem.mounted_sessions[0] ??
                        state.sessionId ??
                        undefined,
                    },
                  )}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="sb-btn sb-btn-primary inline-flex"
                >
                  {t("personalLibrary.preview.downloadOriginal")}
                </a>
              </div>
            )}
          </div>
        )}
      </ModalContainer>
    </div>
  );
};
