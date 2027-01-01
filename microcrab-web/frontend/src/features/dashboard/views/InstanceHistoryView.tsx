import { useCallback, useEffect, useRef, useState } from "react";
import { fetchInstanceReceipts, type InstanceReceiptDto } from "../../../client/instance";
import { t } from "../../../i18n";

export function InstanceHistoryView({
  apiBase,
  refreshSignal = 0,
  onUnauthorized,
}: {
  apiBase: string;
  refreshSignal?: number;
  onUnauthorized?: () => void;
}) {
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState("");
  const [items, setItems] = useState<InstanceReceiptDto[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextBefore, setNextBefore] = useState<number | null>(null);
  const requestSeqRef = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const loadMoreAbortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
      loadMoreAbortRef.current?.abort();
    };
  }, []);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    loadMoreAbortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++requestSeqRef.current;
    setLoading(true);
    setLoadingMore(false);
    setError("");
    try {
      const res = await fetchInstanceReceipts(apiBase, 25, undefined, controller.signal);
      if (!mountedRef.current || controller.signal.aborted || seq !== requestSeqRef.current) return;
      if (!res.ok) {
        setItems([]);
        setHasMore(false);
        setNextBefore(null);
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setItems(res.data.items);
      setHasMore(res.data.has_more);
      setNextBefore(res.data.next_before_seq);
    } catch (e) {
      if (!mountedRef.current || controller.signal.aborted || seq !== requestSeqRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mountedRef.current && !controller.signal.aborted && seq === requestSeqRef.current) {
        setLoading(false);
      }
    }
  }, [apiBase, onUnauthorized]);

  useEffect(() => {
    void load();
  }, [load, refreshSignal]);

  const loadMore = async () => {
    if (!hasMore || nextBefore == null || loadingMore) return;
    loadMoreAbortRef.current?.abort();
    const controller = new AbortController();
    loadMoreAbortRef.current = controller;
    const seq = requestSeqRef.current;
    setLoadingMore(true);
    try {
      const res = await fetchInstanceReceipts(apiBase, 25, nextBefore, controller.signal);
      if (!mountedRef.current || controller.signal.aborted || seq !== requestSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          setItems([]);
          setHasMore(false);
          setNextBefore(null);
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setItems((prev) => [...prev, ...res.data.items]);
      setHasMore(res.data.has_more);
      setNextBefore(res.data.next_before_seq);
    } catch (e) {
      if (mountedRef.current && !controller.signal.aborted && seq === requestSeqRef.current) {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (mountedRef.current && !controller.signal.aborted && seq === requestSeqRef.current) {
        setLoadingMore(false);
      }
    }
  };

  return (
    <div className="sb-view-container" data-testid="instance-history-view">
      <div className="sb-card p-6">
        <div style={{ marginBottom: "1rem" }}>
          <h2 className="text-sm font-semibold">{t("instance.history.title")}</h2>
          <p className="setup-help">{t("instance.history.scopeNote")}</p>
        </div>
        {error ? (
          <p className="inline-notice" role="alert" data-tone="danger">
            {error}
          </p>
        ) : null}
        {loading && items.length === 0 ? (
          <div className="text-xs text-neutral-400" role="status">
            {t("instance.loading")}
          </div>
        ) : items.length === 0 ? (
          <p className="setup-help">{t("instance.history.empty")}</p>
        ) : (
          <div style={{ overflowX: "auto" }}>
            <table className="text-xs" style={{ width: "100%", textAlign: "left" }}>
              <thead>
                <tr className="text-neutral-400">
                  <th style={{ padding: "0.5rem 0.75rem 0.5rem 0" }}>{t("instance.history.action")}</th>
                  <th style={{ padding: "0.5rem 0.75rem 0.5rem 0" }}>{t("instance.history.object")}</th>
                  <th style={{ padding: "0.5rem 0.75rem 0.5rem 0" }}>{t("instance.history.actor")}</th>
                  <th style={{ padding: "0.5rem 0.75rem 0.5rem 0" }}>{t("instance.history.outcome")}</th>
                  <th style={{ padding: "0.5rem 0.75rem 0.5rem 0" }}>{t("instance.history.revision")}</th>
                  <th style={{ padding: "0.5rem 0" }}>{t("instance.history.time")}</th>
                </tr>
              </thead>
              <tbody>
                {items.map((row) => (
                  <tr key={row.seq}>
                    <td className="monospace-text" style={{ padding: "0.4rem 0.75rem 0.4rem 0" }}>
                      {row.action}
                    </td>
                    <td className="monospace-text" style={{ padding: "0.4rem 0.75rem 0.4rem 0" }}>
                      {row.object_label}
                    </td>
                    <td className="monospace-text" style={{ padding: "0.4rem 0.75rem 0.4rem 0" }}>
                      {row.actor_ref}
                    </td>
                    <td style={{ padding: "0.4rem 0.75rem 0.4rem 0" }}>{row.outcome}</td>
                    <td style={{ padding: "0.4rem 0.75rem 0.4rem 0" }}>{row.revision}</td>
                    <td style={{ padding: "0.4rem 0" }}>
                      {new Date(row.created_at_ms).toISOString()}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        {hasMore ? (
          <div style={{ marginTop: "0.75rem" }}>
            <button type="button" className="ghost-btn" disabled={loadingMore} onClick={loadMore}>
              {t("instance.history.loadMore")}
            </button>
          </div>
        ) : null}
      </div>
    </div>
  );
}
