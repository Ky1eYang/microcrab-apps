import React, { useMemo } from "react";
import {
  formatLibraryBytes,
  type PersonalLibraryQuota,
} from "../../../client/library";
import { t } from "../../../i18n";

interface QuotaSegment {
  key: "images" | "documents" | "captures" | "agent_wasm";
  label: string;
  bytes: number;
  widthPct: number;
  sharePct: number;
  cls: string;
  dotCls: string;
}

export const StorageQuotaBar: React.FC<{
  quota: PersonalLibraryQuota;
  showEntries?: boolean;
}> = ({ quota, showEntries = true }) => {
  const maxBytes = Math.max(1, quota.max_bytes);
  const totalPct = Math.min(
    100,
    Math.round((quota.used_bytes / maxBytes) * 100),
  );

  const segments = useMemo<QuotaSegment[]>(() => {
    const bd = quota.breakdown;
    const raw = [
      {
        key: "images" as const,
        label: t("storageQuota.category.images"),
        bytes: bd?.images_bytes ?? 0,
        cls: "sb-quota-seg-images",
        dotCls: "sb-quota-dot-images",
      },
      {
        key: "documents" as const,
        label: t("storageQuota.category.documents"),
        bytes: bd?.documents_bytes ?? 0,
        cls: "sb-quota-seg-documents",
        dotCls: "sb-quota-dot-documents",
      },
      {
        key: "captures" as const,
        label: t("storageQuota.category.captures"),
        bytes: bd?.captures_bytes ?? 0,
        cls: "sb-quota-seg-captures",
        dotCls: "sb-quota-dot-captures",
      },
      {
        key: "agent_wasm" as const,
        label: t("storageQuota.category.agentWasm"),
        bytes: bd?.agent_wasm_bytes ?? 0,
        cls: "sb-quota-seg-agent",
        dotCls: "sb-quota-dot-agent",
      },
    ];
    if (!bd) {
      return [
        {
          key: "documents",
          label: t("storageQuota.category.documents"),
          bytes: quota.used_bytes,
          widthPct: totalPct,
          sharePct: totalPct,
          cls: "sb-quota-seg-documents",
          dotCls: "sb-quota-dot-documents",
        },
      ];
    }
    const rawPcts = raw.map((item) => (item.bytes / maxBytes) * 100);
    const sumRaw = rawPcts.reduce((acc, v) => acc + v, 0);
    const scale = sumRaw > 100 ? 100 / sumRaw : 1;
    const denominator = Math.max(1, quota.used_bytes);
    return raw.map((item, idx) => ({
      ...item,
      widthPct: Math.max(0, rawPcts[idx] * scale),
      sharePct:
        quota.used_bytes > 0
          ? Math.round((item.bytes / denominator) * 100)
          : 0,
    }));
  }, [quota, maxBytes, totalPct]);

  return (
    <div className="sb-terminal-box p-3.5 space-y-2" data-testid="storage-quota-bar">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-2">
          <span className="font-medium text-neutral-200">
            {t("personalLibrary.quota.title")}
          </span>
          <span className="sb-tag-pill font-mono">
            {formatLibraryBytes(quota.used_bytes)} /{" "}
            {formatLibraryBytes(quota.max_bytes)}
          </span>
          <span className="text-neutral-400 font-mono">({totalPct}%)</span>
        </div>
        {showEntries && (
          <span className="text-neutral-400 font-mono">
            {t("personalLibrary.quota.entries", {
              count: quota.object_count,
              max: quota.max_entries,
            })}
          </span>
        )}
      </div>

      <div
        className="sb-quota-bar sb-quota-segmented"
        role="meter"
        aria-valuenow={totalPct}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-label={t("personalLibrary.quota.aria", { pct: totalPct })}
      >
        {segments.map((seg) =>
          seg.widthPct > 0 ? (
            <div
              key={seg.key}
              className={`sb-quota-seg ${seg.cls}`}
              style={{ width: `${seg.widthPct}%` }}
              title={`${seg.label}: ${formatLibraryBytes(seg.bytes)} (${seg.sharePct}%)`}
            />
          ) : null,
        )}
      </div>

      {quota.breakdown && (
        <div className="sb-quota-legend">
          {segments.map((seg) => (
            <span key={seg.key} className="sb-quota-legend-item">
              <span className={`sb-quota-dot ${seg.dotCls}`} aria-hidden="true" />
              <span>{seg.label}</span>
              <span className="font-mono text-neutral-300">
                {formatLibraryBytes(seg.bytes)}
              </span>
              {seg.bytes > 0 && (
                <span className="font-mono text-neutral-500">
                  ({seg.sharePct}%)
                </span>
              )}
            </span>
          ))}
          {(quota.agent_wasm_dedup_count ?? 0) > 0 && (
            <span className="text-neutral-500 font-mono">
              {t("storageQuota.dedupNote", {
                count: quota.agent_wasm_dedup_count ?? 0,
              })}
            </span>
          )}
        </div>
      )}
    </div>
  );
};
