import { useCallback, useEffect, useRef, useState } from "react";
import { fetchInstanceOverview, type InstanceOverviewDto } from "../../../client/instance";
import { t } from "../../../i18n";

export function InstanceOverviewView({
  apiBase,
  refreshSignal = 0,
  onUnauthorized,
}: {
  apiBase: string;
  refreshSignal?: number;
  onUnauthorized?: () => void;
}) {
  const [range, setRange] = useState<"24h" | "7d" | "30d">("7d");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [data, setData] = useState<InstanceOverviewDto | null>(null);
  const requestSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++requestSeqRef.current;
    setLoading(true);
    setError("");
    try {
      const res = await fetchInstanceOverview(apiBase, range, controller.signal);
      if (controller.signal.aborted || seq !== requestSeqRef.current) return;
      if (!res.ok) {
        setData(null);
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setData(res.data);
    } catch (e) {
      if (controller.signal.aborted || seq !== requestSeqRef.current) return;
      setData(null);
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (!controller.signal.aborted && seq === requestSeqRef.current) {
        setLoading(false);
      }
    }
  }, [apiBase, range, onUnauthorized]);

  useEffect(() => {
    void load();
    return () => {
      abortRef.current?.abort();
    };
  }, [load, refreshSignal]);

  const unavail = t("instance.overview.unavailable");
  const tokenTotal = data?.usage.kpi?.usage?.total_tokens?.reported_total;

  return (
    <div className="sb-view-container" data-testid="instance-overview-view">
      <div className="sb-card p-6">
        <div
          style={{
            display: "flex",
            flexWrap: "wrap",
            alignItems: "center",
            justifyContent: "space-between",
            gap: "0.5rem",
            marginBottom: "1rem",
          }}
        >
          <div>
            <h2 className="text-sm font-semibold">{t("instance.overview.title")}</h2>
            <p className="setup-help">{t("instance.overview.scopeNote")}</p>
          </div>
          <div style={{ display: "flex", alignItems: "center", gap: "0.5rem" }}>
            {(["24h", "7d", "30d"] as const).map((r) => (
              <button
                key={r}
                type="button"
                className={range === r ? "primary-btn" : "ghost-btn"}
                onClick={() => setRange(r)}
              >
                {r}
              </button>
            ))}
          </div>
        </div>
        {error ? (
          <p className="inline-notice" role="alert" data-tone="danger">
            {error}
          </p>
        ) : null}
        {loading && !data ? (
          <div className="text-xs text-neutral-400" role="status">
            {t("instance.loading")}
          </div>
        ) : data ? (
          <div
            className="text-xs"
            style={{
              display: "grid",
              gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))",
              gap: "0.75rem",
            }}
          >
            <div className="sb-card p-4">
              <div className="text-neutral-400">{t("instance.overview.versions")}</div>
              <div className="monospace-text">server v{data.versions.server_version}</div>
              <div className="monospace-text">
                instance schema v{data.versions.instance_schema_version}
              </div>
            </div>
            <div className="sb-card p-4">
              <div className="text-neutral-400">{t("instance.overview.storage")}</div>
              <div>{data.business_availability}</div>
              <div className="monospace-text">{data.storage.backend ?? unavail}</div>
            </div>
            <div className="sb-card p-4">
              <div className="text-neutral-400">{t("instance.overview.resources")}</div>
              <div>
                {t("instance.overview.providersCount", {
                  active: String(data.resources.providers_active),
                  total: String(data.resources.providers_total),
                })}
              </div>
              <div>
                {t("instance.overview.agentsCount", {
                  active: String(data.resources.agents_active),
                  total: String(data.resources.agents_total),
                })}
              </div>
              <div>
                {t("instance.overview.runtimeReady", {
                  web: data.resources.web_entry_ready ? "ok" : unavail,
                  sandbox: data.resources.sandbox_ready ? "ok" : unavail,
                })}
              </div>
            </div>
            <div className="sb-card p-4">
              <div className="text-neutral-400">{t("instance.overview.sessions")}</div>
              {data.sessions.available ? (
                <>
                  <div>
                    {t("instance.overview.sessionsTotal", {
                      count: String(data.sessions.total ?? unavail),
                    })}
                  </div>
                  <div>
                    {t("instance.overview.sessionsActive", {
                      count: String(data.sessions.active ?? unavail),
                    })}
                  </div>
                  <div>
                    {t("instance.overview.sessionsArchived", {
                      count: String(data.sessions.archived ?? unavail),
                    })}
                  </div>
                </>
              ) : (
                <div className="inline-notice" data-tone="warning">
                  {unavail}
                </div>
              )}
            </div>
            <div className="sb-card p-4">
              <div className="text-neutral-400">{t("instance.overview.usage")}</div>
              {data.usage.available && data.usage.kpi ? (
                <>
                  <div>
                    {t("instance.overview.requests", {
                      count: String(data.usage.kpi.requests),
                    })}
                  </div>
                  <div>
                    {t("instance.overview.todayRequests", {
                      count: String(data.usage.kpi.today_requests),
                    })}
                  </div>
                  <div>
                    {t("instance.overview.tokens", {
                      count: tokenTotal != null ? String(tokenTotal) : unavail,
                    })}
                  </div>
                </>
              ) : (
                <div className="inline-notice" data-tone="warning">
                  {unavail}
                </div>
              )}
            </div>
          </div>
        ) : null}
      </div>
    </div>
  );
}
