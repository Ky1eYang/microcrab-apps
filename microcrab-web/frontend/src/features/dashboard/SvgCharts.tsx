/**
 * ECharts-backed Dashboard Chart Components
 */

import type { EChartsType } from "echarts/core";
import React, { useEffect, useMemo, useRef, useState } from "react";
import { t } from "../../i18n";
import { useAppFields } from "../../state";
import { createChart } from "../visualizers/echarts-engine";
import { useVisualTheme } from "../visualizers/theme";
import type {
  ModelDistribution,
  ModelMetricMode,
  TrendPoint,
} from "./types";

function resolveCssToken(value: string, fallback = "#8fa5c4"): string {
  if (typeof document === "undefined") return fallback;
  const match = value.match(/^var\((--[^),\s]+)(?:\s*,\s*([^)]+))?\)$/);
  if (!match) return value || fallback;
  const resolved = getComputedStyle(document.documentElement)
    .getPropertyValue(match[1])
    .trim();
  return resolved || match[2]?.trim() || fallback;
}

function withAlpha(color: string, alpha: number): string {
  const hex = color.trim();
  if (/^#[0-9a-fA-F]{6}$/.test(hex)) {
    const r = Number.parseInt(hex.slice(1, 3), 16);
    const g = Number.parseInt(hex.slice(3, 5), 16);
    const b = Number.parseInt(hex.slice(5, 7), 16);
    return `rgba(${r}, ${g}, ${b}, ${alpha})`;
  }
  return color;
}

function formatMetricNumber(val: number, isPercent = false): string {
  if (isPercent) return `${val.toFixed(1)}%`;
  if (Math.abs(val) >= 1_000_000) return `${(val / 1_000_000).toFixed(1)}M`;
  if (Math.abs(val) >= 1_000) return `${(val / 1_000).toFixed(1)}K`;
  if (val % 1 !== 0) return val.toFixed(2);
  return val.toString();
}

function formatTokenScale(val: number, unit: "millions" | "tokens"): string {
  if (unit === "millions") return `${val.toFixed(1)}M`;
  if (val >= 1_000_000) return `${(val / 1_000_000).toFixed(2)}M`;
  if (val >= 1_000) return `${(val / 1_000).toFixed(1)}K`;
  return Math.round(val).toLocaleString();
}

function escapeHtml(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

// ============================================================================
// 1. DonutChart: Model Distribution Ring Chart
// ============================================================================

export interface DonutChartProps {
  data: ModelDistribution[];
  metric?: ModelMetricMode;
  tokenUnit?: "millions" | "tokens";
  onMetricChange?: (metric: ModelMetricMode) => void;
  selectedModel?: string | null;
  onSelectModel?: (model: string) => void;
  showLegend?: boolean;
  className?: string;
}

export const DonutChart: React.FC<DonutChartProps> = ({
  data,
  metric = "token",
  tokenUnit = "millions",
  onMetricChange,
  selectedModel,
  onSelectModel,
  showLegend = true,
  className = "",
}) => {
  useAppFields(["resolvedLocale"]);
  const theme = useVisualTheme();
  const chartHostRef = useRef<HTMLDivElement>(null);
  const chartRef = useRef<EChartsType | null>(null);
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);
  const [ready, setReady] = useState(false);

  const onSelectRef = useRef(onSelectModel);
  onSelectRef.current = onSelectModel;

  const { totalVal, slices } = useMemo(() => {
    const total = data.reduce(
      (sum, item) =>
        sum + (metric === "token" ? item.tokenVal : item.actualVal),
      0,
    );
    const computedSlices = data.map((item, idx) => {
      const val = metric === "token" ? item.tokenVal : item.actualVal;
      const fraction = total > 0 ? val / total : 0;
      return {
        item,
        idx,
        val,
        fraction,
        percent: (fraction * 100).toFixed(1),
      };
    });
    return { totalVal: total, slices: computedSlices };
  }, [data, metric]);

  const hasDataRef = useRef(totalVal > 0);
  hasDataRef.current = totalVal > 0;

  useEffect(() => {
    const el = chartHostRef.current;
    if (!el) return;
    const instance = createChart(el, theme);
    chartRef.current = instance;
    setReady(true);

    const observer = new ResizeObserver(() => {
      try {
        instance.resize();
      } catch {
        /* disposed */
      }
    });
    observer.observe(el);

    instance.on("mouseover", (params: { dataIndex?: number }) => {
      if (typeof params.dataIndex === "number" && hasDataRef.current) {
        setHoveredIdx(params.dataIndex);
      }
    });
    instance.on("mouseout", () => {
      setHoveredIdx(null);
    });
    instance.on("click", (params: { name?: string }) => {
      if (params.name && hasDataRef.current) {
        onSelectRef.current?.(params.name);
      }
    });

    return () => {
      setReady(false);
      observer.disconnect();
      instance.dispose();
      chartRef.current = null;
    };
  }, [theme]);

  useEffect(() => {
    const instance = chartRef.current;
    if (!ready || !instance) return;

    const textColor = resolveCssToken("var(--text)", "#ededef");
    const mutedColor = resolveCssToken("var(--text-2)", "#a0a4ad");
    const borderColor = resolveCssToken("var(--border)", "#2b2e35");
    const surfaceColor = resolveCssToken("var(--surface)", "#1d1f22");
    const hasData = totalVal > 0 && slices.some((slice) => slice.val > 0);
    const activeSlice = hoveredIdx !== null ? slices[hoveredIdx] : null;

    const centerSub = activeSlice
      ? activeSlice.item.model.length > 14
        ? `${activeSlice.item.model.slice(0, 12)}...`
        : activeSlice.item.model
      : metric === "token"
        ? t("usage.charts.totalUsage")
        : t("usage.charts.refEstimate");
    const centerMain = activeSlice
      ? metric === "token"
        ? activeSlice.item.tokenStr
        : activeSlice.item.actual
      : metric === "token"
        ? formatTokenScale(totalVal, tokenUnit)
        : `$${totalVal.toFixed(4)}`;

    const seriesData = hasData
      ? slices
          .filter((slice) => slice.val > 0)
          .map((slice) => {
            const isHovered = hoveredIdx === slice.idx;
            const isSelected = selectedModel === slice.item.model;
            const color = resolveCssToken(slice.item.color, "#8fa5c4");
            const dimmed =
              hoveredIdx !== null && !isHovered && !isSelected ? 0.35 : 1;
            return {
              name: slice.item.model,
              value: slice.val,
              percentText: slice.percent,
              formattedValue:
                metric === "token" ? slice.item.tokenStr : slice.item.actual,
              itemStyle: {
                color,
                opacity: dimmed,
                borderColor:
                  isHovered || isSelected ? textColor : surfaceColor,
                borderWidth: isHovered || isSelected ? 2 : 1,
              },
            };
          })
      : [
          {
            name: "",
            value: 1,
            itemStyle: {
              color: withAlpha(borderColor, 0.35),
              borderWidth: 0,
            },
            tooltip: { show: false },
            emphasis: { disabled: true },
          },
        ];

    instance.setOption(
      {
        backgroundColor: "transparent",
        animationDuration: 240,
        title: {
          text: centerMain,
          subtext: centerSub,
          left: "center",
          top: "center",
          itemGap: 4,
          textStyle: {
            color: textColor,
            fontSize: activeSlice ? 14 : 15,
            fontWeight: 700,
            fontFamily: "var(--font-mono)",
          },
          subtextStyle: {
            color: mutedColor,
            fontSize: 11,
          },
        },
        tooltip: hasData
          ? {
              trigger: "item",
              backgroundColor: surfaceColor,
              borderColor,
              textStyle: { color: textColor, fontSize: 12 },
              formatter: (params: unknown) => {
                const item = params as {
                  name?: string;
                  data?: { formattedValue?: string; percentText?: string };
                };
                if (!item.name) return "";
                return `${escapeHtml(item.name)}: ${escapeHtml(item.data?.formattedValue ?? "")} (${escapeHtml(item.data?.percentText ?? "0")}%)`;
              },
            }
          : { show: false },
        series: [
          {
            type: "pie",
            radius: ["56%", "84%"],
            center: ["50%", "50%"],
            avoidLabelOverlap: false,
            padAngle: slices.length > 1 && hasData ? 2 : 0,
            label: { show: false },
            labelLine: { show: false },
            emphasis: {
              scale: true,
              scaleSize: 4,
            },
            data: seriesData,
          },
        ],
      },
      { notMerge: true },
    );
  }, [ready, slices, totalVal, metric, tokenUnit, hoveredIdx, selectedModel, theme]);

  return (
    <div className={`flex flex-col h-full ${className}`}>
      {onMetricChange && (
        <div className="flex items-center justify-between mb-3">
          <h3 className="text-xs font-semibold text-neutral-200">
            {t("usage.charts.modelDistribution")}
          </h3>
          <div className="flex items-center gap-1 bg-dash-terminal border border-dash-line rounded p-0.5 text-[11px]">
            <button
              type="button"
              onClick={() => onMetricChange("token")}
              className={`px-2 py-0.5 rounded transition-colors ${
                metric === "token"
                  ? "bg-dash-soft text-neutral-100 font-medium"
                  : "text-neutral-400 hover:text-neutral-200"
              }`}
            >
              Token
            </button>
            <button
              type="button"
              onClick={() => onMetricChange("cost")}
              className={`px-2 py-0.5 rounded transition-colors ${
                metric === "cost"
                  ? "bg-dash-soft text-neutral-100 font-medium"
                  : "text-neutral-400 hover:text-neutral-200"
              }`}
            >
              {t("usage.charts.actualCost")}
            </button>
          </div>
        </div>
      )}

      <div
        className={
          showLegend
            ? "grid grid-cols-1 md:grid-cols-12 gap-4 items-center flex-1"
            : "flex items-center justify-center flex-1"
        }
      >
        <div
          className={
            showLegend
              ? "md:col-span-5 relative flex items-center justify-center"
              : "relative flex items-center justify-center"
          }
        >
          <div
            ref={chartHostRef}
            className="w-48 h-48 max-w-full select-none"
            role="img"
            aria-label={t("usage.charts.donutAria")}
          />
        </div>

        {showLegend && (
          <div className="md:col-span-7 overflow-x-auto w-full">
            <table className="w-full text-left border-collapse">
              <thead>
                <tr className="border-b border-dash-line text-[11px] text-neutral-400">
                  <th className="pb-1.5 font-medium">{t("usage.col.model")}</th>
                  <th className="pb-1.5 font-medium text-right">
                    {t("usage.charts.requests")}
                  </th>
                  <th className="pb-1.5 font-medium text-right">
                    {metric === "token" ? "Token" : t("usage.charts.actualCost")}
                  </th>
                  <th className="pb-1.5 font-medium text-right">
                    {t("usage.charts.share")}
                  </th>
                </tr>
              </thead>
              <tbody className="divide-y divide-dash-line text-xs font-mono">
                {slices.map((slice) => {
                  const isHovered = hoveredIdx === slice.idx;
                  const isSelected = selectedModel === slice.item.model;

                  return (
                    <tr
                      key={slice.item.model}
                      onMouseEnter={() => setHoveredIdx(slice.idx)}
                      onMouseLeave={() => setHoveredIdx(null)}
                      onClick={() => onSelectModel?.(slice.item.model)}
                      className={`cursor-pointer transition-colors ${
                        isHovered || isSelected
                          ? "bg-dash-soft"
                          : "hover:bg-dash-soft"
                      }`}
                    >
                      <td className="py-1.5 flex items-center gap-2 text-neutral-200">
                        <span
                          className="w-2.5 h-2.5 rounded-full shrink-0"
                          style={{ backgroundColor: slice.item.color }}
                        />
                        <span
                          className="truncate max-w-[120px]"
                          title={slice.item.model}
                        >
                          {slice.item.model}
                        </span>
                      </td>
                      <td className="py-1.5 text-right text-neutral-400">
                        {slice.item.req.toLocaleString()}
                      </td>
                      <td className="py-1.5 text-right text-neutral-200 font-semibold">
                        {metric === "token"
                          ? slice.item.tokenStr
                          : slice.item.actual}
                      </td>
                      <td className="py-1.5 text-right text-neutral-400">
                        {slice.percent}%
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
};

// ============================================================================
// 2. TrendAreaChart: Multi-Series Smooth Area/Line Chart (ECharts)
// ============================================================================

export interface TrendAreaChartProps {
  points: TrendPoint[];
  tokenUnit?: "millions" | "tokens";
  height?: number;
  timeRangeText?: string;
  className?: string;
}

interface SeriesItem {
  key: keyof Omit<TrendPoint, "label">;
  label: string;
  color: string;
  yAxis: "left" | "right";
  unit: string;
}

const TREND_SERIES: SeriesItem[] = [
  {
    key: "input",
    label: "Input",
    color: "var(--chart-2)",
    yAxis: "left",
    unit: "M",
  },
  {
    key: "output",
    label: "Output",
    color: "var(--chart-1)",
    yAxis: "left",
    unit: "M",
  },
  {
    key: "cacheCreate",
    label: "Cache Creation",
    color: "var(--chart-4)",
    yAxis: "left",
    unit: "M",
  },
  {
    key: "cacheRead",
    label: "Cache Read",
    color: "var(--chart-6)",
    yAxis: "left",
    unit: "M",
  },
  {
    key: "hitRate",
    label: "Cache Hit Rate",
    color: "var(--chart-3)",
    yAxis: "right",
    unit: "%",
  },
];

export const TrendAreaChart: React.FC<TrendAreaChartProps> = ({
  points,
  tokenUnit = "millions",
  height = 260,
  timeRangeText,
  className = "",
}) => {
  useAppFields(["resolvedLocale"]);
  const theme = useVisualTheme();
  const chartHostRef = useRef<HTMLDivElement>(null);
  const chartRef = useRef<EChartsType | null>(null);
  const [ready, setReady] = useState(false);
  const [activeSeries, setActiveSeries] = useState<Record<string, boolean>>({
    input: true,
    output: true,
    cacheCreate: true,
    cacheRead: true,
    hitRate: true,
  });

  const toggleSeries = (key: string) => {
    setActiveSeries((prev) => ({ ...prev, [key]: !prev[key] }));
  };

  useEffect(() => {
    const el = chartHostRef.current;
    if (!el) return;
    const instance = createChart(el, theme);
    chartRef.current = instance;
    setReady(true);

    const observer = new ResizeObserver(() => {
      try {
        instance.resize();
      } catch {
        /* disposed */
      }
    });
    observer.observe(el);

    return () => {
      setReady(false);
      observer.disconnect();
      instance.dispose();
      chartRef.current = null;
    };
  }, [theme]);

  useEffect(() => {
    const instance = chartRef.current;
    if (!ready || !instance) return;

    const textColor = resolveCssToken("var(--text)", "#ededef");
    const mutedColor = resolveCssToken("var(--text-2)", "#a0a4ad");
    const borderColor = resolveCssToken("var(--border)", "#2b2e35");
    const surfaceColor = resolveCssToken("var(--surface)", "#1d1f22");
    const hitRateColor = resolveCssToken("var(--chart-3)", "#b3a3c9");
    const snapshotLabel = t("usage.charts.snapshot");

    const xLabels = points.map((p) => p.label);
    const series = TREND_SERIES.filter((s) => activeSeries[s.key]).map((s) => {
      const resolvedColor = resolveCssToken(s.color, "#8fa5c4");
      return {
        name: s.label,
        type: "line" as const,
        yAxisIndex: s.yAxis === "right" ? 1 : 0,
        smooth: 0.35,
        showSymbol: false,
        symbol: "circle",
        symbolSize: 7,
        lineStyle: {
          color: resolvedColor,
          width: s.key === "hitRate" ? 2.5 : 1.75,
        },
        itemStyle: {
          color: resolvedColor,
          borderColor: surfaceColor,
          borderWidth: 2,
        },
        areaStyle:
          s.yAxis === "left"
            ? {
                color: {
                  type: "linear" as const,
                  x: 0,
                  y: 0,
                  x2: 0,
                  y2: 1,
                  colorStops: [
                    { offset: 0, color: withAlpha(resolvedColor, 0.25) },
                    { offset: 1, color: withAlpha(resolvedColor, 0.01) },
                  ],
                },
              }
            : undefined,
        data: points.map((p) =>
          s.yAxis === "right"
            ? Math.min(100, Math.max(0, Number(p.hitRate) || 0))
            : Number(p[s.key]) || 0,
        ),
      };
    });

    instance.setOption(
      {
        backgroundColor: "transparent",
        animationDuration: 220,
        grid: {
          top: 18,
          right: 46,
          bottom: 28,
          left: 52,
        },
        tooltip: {
          trigger: "axis",
          backgroundColor: surfaceColor,
          borderColor,
          textStyle: { color: textColor, fontSize: 11 },
          axisPointer: {
            type: "line",
            lineStyle: {
              color: withAlpha(textColor, 0.4),
              type: "dashed",
              width: 1.2,
            },
          },
          formatter: (params: unknown) => {
            const list = Array.isArray(params) ? params : [];
            if (list.length === 0) return "";
            const header = escapeHtml(
              String((list[0] as { axisValueLabel?: string }).axisValueLabel ?? ""),
            );
            const rows = list
              .map((entry) => {
                const item = entry as {
                  seriesName?: string;
                  value?: number;
                  color?: string;
                };
                const meta = TREND_SERIES.find(
                  (s) => s.label === item.seriesName,
                );
                const valText =
                  meta?.unit === "%"
                    ? `${Number(item.value ?? 0).toFixed(1)}%`
                    : formatTokenScale(Number(item.value ?? 0), tokenUnit);
                const dotColor = escapeHtml(
                  typeof item.color === "string"
                    ? item.color
                    : resolveCssToken(meta?.color ?? "", "#8fa5c4"),
                );
                return `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px"><span><span style="display:inline-block;width:8px;height:8px;border-radius:999px;background:${dotColor};margin-right:6px"></span>${escapeHtml(item.seriesName ?? "")}:</span><strong>${escapeHtml(valText)}</strong></div>`;
              })
              .join("");
            return `<div style="font-family:var(--font-mono);min-width:168px"><div style="display:flex;justify-content:space-between;gap:12px;padding-bottom:4px;margin-bottom:4px;border-bottom:1px solid ${escapeHtml(borderColor)}"><strong>${header}</strong><span style="opacity:0.7">${escapeHtml(snapshotLabel)}</span></div>${rows}</div>`;
          },
        },
        xAxis: {
          type: "category",
          boundaryGap: false,
          data: xLabels,
          axisLine: { show: false },
          axisTick: { show: false },
          axisLabel: {
            color: mutedColor,
            fontSize: 10,
            fontFamily: "var(--font-mono)",
          },
        },
        yAxis: [
          {
            type: "value",
            min: 0,
            splitLine: {
              lineStyle: {
                color: withAlpha(borderColor, 0.6),
                type: "dashed",
              },
            },
            axisLabel: {
              color: mutedColor,
              fontSize: 10,
              fontFamily: "var(--font-mono)",
              formatter: (value: number) => formatMetricNumber(value),
            },
          },
          {
            type: "value",
            min: 0,
            max: 100,
            splitLine: { show: false },
            axisLabel: {
              color: hitRateColor,
              fontSize: 10,
              fontFamily: "var(--font-mono)",
              formatter: (value: number) => `${Math.round(value)}%`,
            },
          },
        ],
        series,
      },
      { notMerge: true },
    );
  }, [ready, points, activeSeries, tokenUnit, theme]);

  return (
    <div className={`flex flex-col h-full ${className}`}>
      <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 mb-3">
        <div className="flex items-center gap-2">
          <h3 className="text-xs font-semibold text-neutral-200">
            {t("usage.charts.tokenTrend")}
          </h3>
          {timeRangeText && (
            <span className="text-[11px] text-neutral-500 font-mono hidden md:inline">
              {timeRangeText}
            </span>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2.5 select-none">
          {TREND_SERIES.map((s) => {
            const isActive = activeSeries[s.key];
            return (
              <button
                key={s.key}
                type="button"
                onClick={() => toggleSeries(s.key)}
                className={`flex items-center gap-1.5 text-[11px] px-2 py-0.5 rounded border ${
                  isActive
                    ? "border-transparent text-neutral-200 font-medium"
                    : "border-transparent text-neutral-500 opacity-50 hover:opacity-80"
                }`}
                style={{
                  backgroundColor: isActive
                    ? "color-mix(in srgb, var(--text) 5%, transparent)"
                    : "transparent",
                }}
              >
                <span
                  className="w-2.5 h-2.5 rounded-full border-2"
                  style={{
                    borderColor: s.color,
                    backgroundColor: isActive ? s.color : "transparent",
                  }}
                />
                <span>{s.label}</span>
              </button>
            );
          })}
        </div>
      </div>

      <div className="relative flex-1 w-full min-h-[200px]">
        <div
          ref={chartHostRef}
          className="w-full"
          style={{ height: `${height}px` }}
        />
      </div>
    </div>
  );
};
