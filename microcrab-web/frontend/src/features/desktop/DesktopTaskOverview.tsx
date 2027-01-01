import { useMemo, useState } from "react";
import { useApp } from "../../state";
import type { SessionView } from "../../client/types";

type TaskFilter = "all" | "running" | "approval" | "done" | "failed";

function classifySession(s: SessionView): Exclude<TaskFilter, "all"> {
  if (s.awaitingInteraction) return "approval";
  if (s.status === "busy" || s.status === "running") return "running";
  if (s.status === "faulted" || s.status === "failed" || s.status === "error") return "failed";
  return "done";
}

function statusText(s: SessionView): string {
  const kind = classifySession(s);
  switch (kind) {
    case "approval":
      return "等待批准";
    case "running":
      return "运行中";
    case "failed":
      return "失败";
    default:
      return "空闲 / 已完成";
  }
}

export function DesktopTaskOverview({
  onClose,
  onSelectSession,
}: {
  onClose: () => void;
  onSelectSession?: () => void;
}) {
  const { state, dispatch } = useApp();
  const [filter, setFilter] = useState<TaskFilter>("all");
  const [confirmBatchStop, setConfirmBatchStop] = useState(false);

  const sessions = state.sessions;
  const counts = useMemo(() => {
    const c = { all: sessions.length, running: 0, approval: 0, done: 0, failed: 0 };
    for (const s of sessions) c[classifySession(s)]++;
    return c;
  }, [sessions]);

  const filtered = useMemo(
    () => (filter === "all" ? sessions : sessions.filter((s) => classifySession(s) === filter)),
    [sessions, filter],
  );

  const runningSessions = useMemo(
    () => sessions.filter((s) => classifySession(s) === "running" || classifySession(s) === "approval"),
    [sessions],
  );

  const handleBatchStop = async () => {
    setConfirmBatchStop(false);
    for (const s of runningSessions) {
      await dispatch({ type: "Attach", value: s.id });
      await dispatch({ type: "Interrupt" });
    }
  };

  return (
    <section className="mc-desk-overview" data-testid="desktop-task-overview" aria-label="任务总览">
      <header className="mc-desk-overview-header">
        <div>
          <h2>任务总览</h2>
          <p className="mc-desk-muted">
            汇总当前工作环境中的全部会话任务（共 {counts.all} 项，运行中 {counts.running}，待批准{" "}
            {counts.approval}）
          </p>
        </div>
        <div className="mc-desk-actions">
          {runningSessions.length > 0 && (
            <button
              type="button"
              className="mc-desk-btn mc-desk-btn-danger"
              onClick={() => setConfirmBatchStop(true)}
            >
              批量停止 ({runningSessions.length})
            </button>
          )}
          <button type="button" className="mc-desk-btn" onClick={onClose}>
            返回对话
          </button>
        </div>
      </header>

      <div className="mc-desk-filter-bar" role="tablist" aria-label="任务筛选">
        {(
          [
            ["all", `全部 (${counts.all})`],
            ["running", `运行中 (${counts.running})`],
            ["approval", `等待批准 (${counts.approval})`],
            ["done", `已完成 (${counts.done})`],
            ["failed", `失败 (${counts.failed})`],
          ] as [TaskFilter, string][]
        ).map(([key, label]) => (
          <button
            key={key}
            type="button"
            role="tab"
            aria-selected={filter === key}
            className="mc-desk-filter-pill"
            data-selected={filter === key ? "true" : "false"}
            onClick={() => setFilter(key)}
          >
            {label}
          </button>
        ))}
      </div>

      {confirmBatchStop && (
        <div className="mc-desk-inline-confirm" role="alertdialog" aria-label="确认批量停止">
          <span>确认停止 {runningSessions.length} 个正在运行或等待处理的任务吗？</span>
          <div className="mc-desk-actions">
            <button type="button" className="mc-desk-btn" onClick={() => setConfirmBatchStop(false)}>
              取消
            </button>
            <button type="button" className="mc-desk-btn-primary" onClick={() => void handleBatchStop()}>
              确认停止
            </button>
          </div>
        </div>
      )}

      <div className="mc-desk-overview-list">
        {filtered.length === 0 ? (
          <div className="mc-desk-empty">
            <p>该分类下暂无任务</p>
          </div>
        ) : (
          filtered.map((s) => {
            const kind = classifySession(s);
            return (
              <div key={s.id} className="mc-desk-task-row" data-kind={kind}>
                <div className="mc-desk-task-main">
                  <span className={`mc-desk-task-dot mc-desk-task-dot-${kind}`} />
                  <div className="mc-desk-task-info">
                    <div className="mc-desk-task-title">{s.title || "未命名会话"}</div>
                    <div className="mc-desk-task-meta">
                      <span>{statusText(s)}</span>
                      {s.agent && <span>· {s.agent}</span>}
                      {s.model?.id && <span>· {s.model.id}</span>}
                    </div>
                  </div>
                </div>
                <div className="mc-desk-actions">
                  <button
                    type="button"
                    className="mc-desk-btn"
                    onClick={() => {
                      onSelectSession?.();
                      void dispatch({ type: "Attach", value: s.id });
                      onClose();
                    }}
                  >
                    打开
                  </button>
                </div>
              </div>
            );
          })
        )}
      </div>
    </section>
  );
}
