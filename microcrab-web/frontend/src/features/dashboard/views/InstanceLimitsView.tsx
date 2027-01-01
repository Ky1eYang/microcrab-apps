import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import {
  fetchInstanceLimits,
  updateInstanceLimits,
  type InstanceLimitsDto,
} from "../../../client/instance";
import { t } from "../../../i18n";

export function InstanceLimitsView({
  apiBase,
  refreshSignal = 0,
  onUnauthorized,
}: {
  apiBase: string;
  refreshSignal?: number;
  onUnauthorized?: () => void;
}) {
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [meta, setMeta] = useState<InstanceLimitsDto | null>(null);
  const [draft, setDraft] = useState<Record<string, string>>({});
  const requestSeqRef = useRef(0);
  const mutationSeqRef = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
    };
  }, []);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++requestSeqRef.current;
    setLoading(true);
    setError("");
    try {
      const res = await fetchInstanceLimits(apiBase, controller.signal);
      if (controller.signal.aborted || seq !== requestSeqRef.current) return;
      if (!res.ok) {
        setMeta(null);
        setDraft({});
        setNotice("");
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setMeta(res.data);
      const nextDraft: Record<string, string> = {};
      for (const [k, v] of Object.entries(res.data.limits)) {
        nextDraft[k] = String(v);
      }
      setDraft(nextDraft);
    } catch (e) {
      if (controller.signal.aborted || seq !== requestSeqRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (!controller.signal.aborted && seq === requestSeqRef.current) {
        setLoading(false);
      }
    }
  }, [apiBase, onUnauthorized]);

  useEffect(() => {
    void load();
  }, [load, refreshSignal]);

  const handleSave = async (event: FormEvent) => {
    event.preventDefault();
    if (!meta || busy) return;
    const limits: Record<string, number> = {};
    for (const [k, raw] of Object.entries(draft)) {
      const trimmed = raw.trim();
      if (!/^\d+$/.test(trimmed)) {
        setError(t("instance.limits.invalidValue", { key: k }));
        return;
      }
      const num = Number(trimmed);
      const max = meta.hard_limits[k] ?? Number.MAX_SAFE_INTEGER;
      const min =
        k === "max_retained_processes" || k === "max_consecutive_agent_wakes" ? 0 : 1;
      if (!Number.isSafeInteger(num) || num < min || num > max) {
        setError(t("instance.limits.invalidValue", { key: k }));
        return;
      }
      limits[k] = num;
    }
    const mSeq = ++mutationSeqRef.current;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await updateInstanceLimits(apiBase, {
        operation_id: crypto.randomUUID(),
        expected_revision: meta.revision,
        limits,
      });
      if (!mountedRef.current || mSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          setMeta(null);
          setDraft({});
          setNotice("");
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setNotice(
        res.data.restart_required
          ? t("instance.limits.savedRestart")
          : t("instance.limits.saved"),
      );
      await load();
    } catch (e) {
      if (mountedRef.current && mSeq === mutationSeqRef.current) {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (mountedRef.current && mSeq === mutationSeqRef.current) {
        setBusy(false);
      }
    }
  };

  return (
    <div className="sb-view-container" data-testid="instance-limits-view">
      <div className="sb-card p-6">
        <div style={{ marginBottom: "1rem" }}>
          <h2 className="text-sm font-semibold">{t("instance.limits.title")}</h2>
          <p className="setup-help">{t("instance.limits.effectNote")}</p>
        </div>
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
        {loading && !meta ? (
          <div className="text-xs text-neutral-400" role="status">
            {t("instance.loading")}
          </div>
        ) : meta ? (
          <form className="setup-form" onSubmit={handleSave}>
            <div
              className="text-xs"
              style={{
                display: "grid",
                gridTemplateColumns: "repeat(auto-fit, minmax(240px, 1fr))",
                gap: "0.75rem",
              }}
            >
              {Object.keys(meta.hard_limits)
                .sort()
                .map((key) => (
                  <label key={key} className="setup-field">
                    <span className="monospace-text">{key}</span>
                    <input
                      type="text"
                      inputMode="numeric"
                      value={draft[key] ?? ""}
                      onChange={(e) =>
                        setDraft((prev) => ({ ...prev, [key]: e.target.value }))
                      }
                    />
                    <span className="setup-help">
                      {t("instance.limits.rangeHint", {
                        def: String(meta.defaults[key] ?? "-"),
                        max: String(meta.hard_limits[key] ?? "-"),
                      })}
                    </span>
                  </label>
                ))}
            </div>
            <div>
              <button type="submit" className="primary-btn" disabled={busy}>
                {t("instance.limits.save")}
              </button>
            </div>
          </form>
        ) : null}
      </div>
    </div>
  );
}
