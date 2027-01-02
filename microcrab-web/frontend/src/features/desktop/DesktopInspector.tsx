import {
  Suspense,
  lazy,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { useApp, useClientPlugins } from "../../state";
import { isSubagent } from "../shared";
import { parseUnifiedDiff, type DiffLine } from "../content-inspection/unified-diff";
import type { Block } from "../../client/types";
import type { InspectorTabId } from "./bridge";
import type { DesktopPluginHealth } from "./navigation";

const TrajectoryView = lazy(() =>
  import("../trajectory").then((m) => ({ default: m.TrajectoryView })),
);
const PluginSidebar = lazy(() =>
  import("../../plugins/PluginSidebar").then((m) => ({ default: m.PluginSidebar })),
);

interface ExtractedChange {
  id: string;
  path: string;
  toolName: string;
  additions: number;
  deletions: number;
  lines: DiffLine[];
  raw: string;
}

interface ExtractedArtifact {
  id: string;
  title: string;
  kind: string;
  preview: string;
  timestampMs: number | null;
}

function asString(value: unknown): string {
  if (typeof value === "string") return value;
  if (value == null) return "";
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

function extractDiffLines(raw: string): DiffLine[] {
  const trimmed = raw.trim();
  if (!trimmed) return [];
  if (trimmed.includes("@@ ") || trimmed.startsWith("diff ") || trimmed.startsWith("--- ")) {
    try {
      const parsed = parseUnifiedDiff(trimmed, 4000);
      if (parsed.length > 0) return parsed;
    } catch {
      // Fall through to line-by-line display
    }
  }
  return trimmed.split(/\r?\n/).slice(0, 600).map((line) => {
    if (line.startsWith("+++") || line.startsWith("---")) return { text: line, role: "diff-file" as const };
    if (line.startsWith("@@")) return { text: line, role: "diff-hunk" as const };
    if (line.startsWith("+")) return { text: line, role: "diff-add" as const };
    if (line.startsWith("-")) return { text: line, role: "diff-delete" as const };
    return { text: line };
  });
}

function extractSessionChanges(blocks: Block[]): ExtractedChange[] {
  const changes: ExtractedChange[] = [];
  for (const b of blocks) {
    if (b.kind !== "tool" || !b.tool) continue;
    const name = (b.tool.name || b.tool.builtin || "").toLowerCase();
    const input = (b.tool.input ?? {}) as Record<string, unknown>;
    const outputStr = asString(b.payload?.text || b.payload?.structured || "");
    const isFileTool =
      name.includes("write") ||
      name.includes("edit") ||
      name.includes("mutate") ||
      name.includes("patch") ||
      name.includes("diff") ||
      outputStr.includes("@@ -");
    if (!isFileTool) continue;

    const path =
      (typeof input.path === "string" && input.path) ||
      (typeof input.file_path === "string" && input.file_path) ||
      (typeof input.target === "string" && input.target) ||
      b.tool.name ||
      "workspace";

    let rawDiff = "";
    if (outputStr.includes("@@ -") || outputStr.startsWith("diff ")) {
      rawDiff = outputStr;
    } else if (typeof input.diff === "string") {
      rawDiff = input.diff;
    } else if (typeof input.patch === "string") {
      rawDiff = input.patch;
    } else if (typeof input.content === "string") {
      const added = input.content
        .split(/\r?\n/)
        .slice(0, 400)
        .map((l) => "+" + l)
        .join("\n");
      rawDiff = `--- /dev/null\n+++ ${path}\n@@ -0,0 +1,${input.content.split(/\r?\n/).length} @@\n${added}`;
    } else if (outputStr) {
      rawDiff = outputStr;
    }

    if (!rawDiff) continue;
    const lines = extractDiffLines(rawDiff);
    let additions = 0;
    let deletions = 0;
    for (const l of lines) {
      if (l.role === "diff-add") additions++;
      else if (l.role === "diff-delete") deletions++;
    }
    changes.push({
      id: b.id,
      path,
      toolName: b.tool.name || b.tool.builtin || "tool",
      additions,
      deletions,
      lines,
      raw: rawDiff,
    });
  }
  return changes;
}

function extractSessionArtifacts(blocks: Block[]): ExtractedArtifact[] {
  const items: ExtractedArtifact[] = [];
  for (const b of blocks) {
    if (b.kind === "tool" && b.tool) {
      const out = asString(b.payload?.text || b.payload?.structured || "");
      if (!out.trim()) continue;
      items.push({
        id: b.id,
        title: b.tool.name || b.tool.builtin || "tool output",
        kind: b.tool.status || "output",
        preview: out.length > 1600 ? out.slice(0, 1600) + "\n…" : out,
        timestampMs: b.endedMs ?? b.startedMs ?? null,
      });
    }
  }
  return items.reverse();
}

export function evaluatePluginHealth(
  topError: string | null,
  entries: ReadonlyArray<{ manifest: { id: string; name?: string }; status?: string; error?: string | null }>,
): DesktopPluginHealth {
  if (topError) {
    return { validationFailed: true, reason: topError };
  }
  const failed = entries.filter(
    (e) =>
      e.status === "error" ||
      e.status === "failed" ||
      e.status === "invalid" ||
      Boolean(e.error),
  );
  if (failed.length > 0 && failed.length === entries.length) {
    const first = failed[0];
    return {
      validationFailed: true,
      reason: first.error || `插件校验失败：${first.manifest.name || first.manifest.id}`,
    };
  }
  return { validationFailed: false, reason: null };
}

export interface DesktopInspectorProps {
  open: boolean;
  tab: InspectorTabId;
  width: number;
  overlay: boolean;
  onClose: () => void;
  onSelectTab: (tab: InspectorTabId) => void;
  onResize: (width: number) => void;
  onPluginHealth?: (health: DesktopPluginHealth) => void;
}

const TABS: { id: InspectorTabId; label: string; shortcut: string }[] = [
  { id: "changes", label: "变更", shortcut: "1" },
  { id: "trace", label: "轨迹", shortcut: "2" },
  { id: "artifacts", label: "产物", shortcut: "3" },
  { id: "subagents", label: "子智能体", shortcut: "4" },
  { id: "plugins", label: "插件", shortcut: "5" },
];

export function DesktopInspector({
  open,
  tab,
  width,
  overlay,
  onClose,
  onSelectTab,
  onResize,
  onPluginHealth,
}: DesktopInspectorProps) {
  const { state, dispatch } = useApp();
  const plugins = useClientPlugins();
  const pluginEntries = plugins.registry?.getSnapshot() ?? [];
  const pluginHealth = useMemo(
    () => evaluatePluginHealth(plugins.error, pluginEntries),
    [plugins.error, pluginEntries],
  );

  useEffect(() => {
    onPluginHealth?.(pluginHealth);
  }, [onPluginHealth, pluginHealth]);

  // If plugin validation failed while Plugins tab was selected, switch cleanly to Changes
  useEffect(() => {
    if (pluginHealth.validationFailed && tab === "plugins") {
      onSelectTab("changes");
    }
  }, [pluginHealth.validationFailed, tab, onSelectTab]);

  const changes = useMemo(
    () => extractSessionChanges(state.transcript.blocks),
    [state.transcript.blocks],
  );
  const artifacts = useMemo(
    () => extractSessionArtifacts(state.transcript.blocks),
    [state.transcript.blocks],
  );
  const subagents = useMemo(
    () => state.transcript.blocks.filter((b) => isSubagent(b)),
    [state.transcript.blocks],
  );

  const [selectedChangeId, setSelectedChangeId] = useState<string | null>(null);
  const [hunkIndex, setHunkIndex] = useState(0);
  const diffContainerRef = useRef<HTMLDivElement>(null);

  const activeChange =
    changes.find((c) => c.id === selectedChangeId) ?? changes[changes.length - 1] ?? null;

  const hunkLineIndices = useMemo(() => {
    if (!activeChange) return [];
    const indices: number[] = [];
    activeChange.lines.forEach((line, idx) => {
      if (line.role === "diff-hunk" || line.role === "diff-file") indices.push(idx);
    });
    return indices;
  }, [activeChange]);

  const handleDiffKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLDivElement>) => {
      if (!e.altKey || hunkLineIndices.length === 0) return;
      if (e.key === "ArrowDown") {
        e.preventDefault();
        const next = Math.min(hunkIndex + 1, hunkLineIndices.length - 1);
        setHunkIndex(next);
        const el = diffContainerRef.current?.querySelector(`[data-diff-line="${hunkLineIndices[next]}"]`);
        el?.scrollIntoView({ block: "center" });
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        const prev = Math.max(hunkIndex - 1, 0);
        setHunkIndex(prev);
        const el = diffContainerRef.current?.querySelector(`[data-diff-line="${hunkLineIndices[prev]}"]`);
        el?.scrollIntoView({ block: "center" });
      }
    },
    [hunkIndex, hunkLineIndices],
  );

  const startDrag = useCallback(
    (e: ReactMouseEvent<HTMLDivElement>) => {
      e.preventDefault();
      const startX = e.clientX;
      const startW = width;
      const onMove = (ev: MouseEvent) => {
        const delta = startX - ev.clientX;
        const clamped = Math.max(360, Math.min(720, Math.round(startW + delta)));
        onResize(clamped);
      };
      const onUp = () => {
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
      };
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    },
    [width, onResize],
  );

  if (!open) return null;

  const totalAdd = changes.reduce((s, c) => s + c.additions, 0);
  const totalDel = changes.reduce((s, c) => s + c.deletions, 0);

  return (
    <>
      {overlay && (
        <div
          className="mc-desk-overlay-backdrop"
          onClick={onClose}
          aria-hidden="true"
        />
      )}
      <aside
        className="mc-desk-inspector"
        data-overlay={overlay ? "true" : "false"}
        data-testid="desktop-inspector"
        style={overlay ? undefined : { width: `${width}px` }}
        aria-label="检查器"
      >
        {!overlay && (
          <div
            className="mc-desk-resizer mc-desk-resizer-left"
            onMouseDown={startDrag}
            role="separator"
            aria-orientation="vertical"
            aria-label="调整检查器宽度"
          />
        )}
        <header className="mc-desk-inspector-header">
          <div className="mc-desk-inspector-tabs" role="tablist" aria-label="检查器标签">
            {TABS.map((item) => {
              const disabled = item.id === "plugins" && pluginHealth.validationFailed;
              const selected = !disabled && tab === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  disabled={disabled}
                  title={
                    disabled
                      ? pluginHealth.reason || "插件校验失败，仅停用插件标签"
                      : `${item.label} (Ctrl/Cmd+${item.shortcut})`
                  }
                  className="mc-desk-inspector-tab"
                  data-selected={selected ? "true" : "false"}
                  data-disabled={disabled ? "true" : "false"}
                  onClick={() => {
                    if (!disabled) onSelectTab(item.id);
                  }}
                >
                  <span>{item.label}</span>
                  {item.id === "changes" && changes.length > 0 && (
                    <span className="mc-desk-tab-count">{changes.length}</span>
                  )}
                  {item.id === "subagents" && subagents.length > 0 && (
                    <span className="mc-desk-tab-count">{subagents.length}</span>
                  )}
                  {disabled && <span className="mc-desk-tab-warn">!</span>}
                </button>
              );
            })}
          </div>
          <button
            type="button"
            className="mc-desk-icon-btn"
            onClick={onClose}
            aria-label="关闭检查器"
            title="关闭检查器 (Esc)"
          >
            ×
          </button>
        </header>

        <div className="mc-desk-inspector-body">
          {tab === "changes" && (
            <div
              className="mc-desk-diff-pane"
              tabIndex={0}
              onKeyDown={handleDiffKeyDown}
              ref={diffContainerRef}
              aria-label="只读差异视图"
            >
              <div className="mc-desk-diff-summary">
                <span>只读差异视图</span>
                {changes.length > 0 ? (
                  <span className="mc-desk-diff-stats">
                    {changes.length} 个变更 ·{" "}
                    <span className="mc-desk-diff-add-text">+{totalAdd}</span>{" "}
                    <span className="mc-desk-diff-del-text">-{totalDel}</span>
                  </span>
                ) : (
                  <span className="mc-desk-muted">Alt+↑/↓ 跳转变更</span>
                )}
              </div>
              {changes.length === 0 ? (
                <div className="mc-desk-empty">
                  <p>当前会话暂无文件变更</p>
                  <p className="mc-desk-muted">智能体写入或修改文件后，将在此以只读差异视图展示。</p>
                </div>
              ) : (
                <>
                  <div className="mc-desk-diff-files">
                    {changes.map((c) => (
                      <button
                        key={c.id}
                        type="button"
                        className="mc-desk-diff-file-row"
                        data-selected={activeChange?.id === c.id ? "true" : "false"}
                        onClick={() => {
                          setSelectedChangeId(c.id);
                          setHunkIndex(0);
                        }}
                      >
                        <span className="mc-desk-diff-file-path">{c.path}</span>
                        <span className="mc-desk-diff-stats">
                          <span className="mc-desk-diff-add-text">+{c.additions}</span>{" "}
                          <span className="mc-desk-diff-del-text">-{c.deletions}</span>
                        </span>
                      </button>
                    ))}
                  </div>
                  {activeChange && (
                    <pre className="mc-desk-diff-code">
                      {activeChange.lines.map((line, idx) => (
                        <div
                          key={idx}
                          data-diff-line={idx}
                          className={`mc-desk-diff-line ${line.role ?? "diff-ctx"}`}
                        >
                          <span className="mc-desk-diff-ln">{idx + 1}</span>
                          <span>{line.text}</span>
                        </div>
                      ))}
                    </pre>
                  )}
                </>
              )}
            </div>
          )}

          {tab === "trace" && (
            <div className="mc-desk-inspector-scroll">
              {state.sessionId ? (
                <Suspense fallback={<div className="mc-desk-empty">正在加载轨迹…</div>}>
                  <TrajectoryView active={true} />
                </Suspense>
              ) : (
                <div className="mc-desk-empty">
                  <p>请先开始或选择一个会话</p>
                  <p className="mc-desk-muted">会话的执行轨迹与工具调用时间线将显示在此处。</p>
                </div>
              )}
            </div>
          )}

          {tab === "artifacts" && (
            <div className="mc-desk-inspector-scroll">
              <div className="mc-desk-diff-summary">
                <span>产物与工具输出 ({artifacts.length})</span>
                {state.sessionId && (
                  <button
                    type="button"
                    className="mc-desk-btn-sm"
                    onClick={() => void dispatch({ type: "SelectViewTab", value: "state" })}
                  >
                    打开完整状态页
                  </button>
                )}
              </div>
              {artifacts.length === 0 ? (
                <div className="mc-desk-empty">
                  <p>当前会话暂无产物</p>
                  <p className="mc-desk-muted">命令输出、生成的文件及结构化结果将汇总在此。</p>
                </div>
              ) : (
                <div className="mc-desk-list">
                  {artifacts.map((art) => (
                    <div key={art.id} className="mc-desk-list-item">
                      <div className="mc-desk-list-item-head">
                        <strong>{art.title}</strong>
                        <span className="mc-desk-muted">{art.kind}</span>
                      </div>
                      <pre className="mc-desk-artifact-pre">{art.preview}</pre>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}

          {tab === "subagents" && (
            <div className="mc-desk-inspector-scroll">
              <div className="mc-desk-diff-summary">
                <span>子智能体 ({subagents.length})</span>
              </div>
              {subagents.length === 0 ? (
                <div className="mc-desk-empty">
                  <p>当前会话暂无子智能体</p>
                  <p className="mc-desk-muted">智能体委派子任务后，其状态与输出将在此展示。</p>
                </div>
              ) : (
                <div className="mc-desk-list">
                  {subagents.map((b) => (
                    <div key={b.id} className="mc-desk-list-item">
                      <div className="mc-desk-list-item-head">
                        <strong>{b.tool?.name || b.tool?.builtin || "子智能体"}</strong>
                        <span className="mc-desk-muted">{b.tool?.status || "running"}</span>
                      </div>
                      {(b.payload?.text || b.payload?.structured) && (
                        <pre className="mc-desk-artifact-pre">
                          {asString(b.payload?.text || b.payload?.structured).slice(0, 800)}
                        </pre>
                      )}
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}

          {tab === "plugins" && (
            <div className="mc-desk-inspector-scroll">
              {pluginHealth.validationFailed ? (
                <div className="mc-desk-empty" role="alert">
                  <p>插件校验失败，已停用插件标签</p>
                  <p className="mc-desk-muted">{pluginHealth.reason}</p>
                </div>
              ) : pluginEntries.length === 0 ? (
                <div className="mc-desk-empty">
                  <p>当前工作区未启用插件</p>
                  <p className="mc-desk-muted">可在设置或会话中管理客户端插件。</p>
                </div>
              ) : (
                <Suspense fallback={<div className="mc-desk-empty">正在加载插件…</div>}>
                  <PluginSidebar desktopInspector />
                </Suspense>
              )}
            </div>
          )}
        </div>
      </aside>
    </>
  );
}
