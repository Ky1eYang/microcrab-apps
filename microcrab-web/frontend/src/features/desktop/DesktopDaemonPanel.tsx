import { useEffect, useState } from "react";
import { t } from "../../i18n";
import { desktopBridge, type DaemonSettings, type DesktopSnapshot } from "./bridge";

export function daemonStatusText(status: string): string {
  switch (status) {
    case "running":
    case "starting":
    case "failed":
      return t("desktop.local.status." + status);
    default:
      return t("desktop.local.status.stopped");
  }
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function DesktopDaemonPanel({
  snapshot,
  onRefresh,
}: {
  snapshot: DesktopSnapshot;
  onRefresh: () => Promise<void>;
}) {
  const info = snapshot.daemon;
  const [showLogs, setShowLogs] = useState(false);
  const [logs, setLogs] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [edit, setEdit] = useState<DaemonSettings | null>(null);
  const [confirm, setConfirm] = useState<"stop" | "restart" | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    const open = () => setShowLogs(true);
    window.addEventListener("microcrab-daemon-logs", open);
    return () => window.removeEventListener("microcrab-daemon-logs", open);
  }, []);

  useEffect(() => {
    if (!showLogs) return;
    let active = true;
    const load = () => {
      void desktopBridge.daemonLogs().then((lines) => {
        if (active) setLogs(lines);
      }).catch((e: unknown) => {
        if (active) setError(message(e));
      });
    };
    load();
    const timer = window.setInterval(load, 1500);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [showLogs]);

  if (!info) return null;
  const local = snapshot.workMode === "local_daemon";
  const status = snapshot.daemonStatus;

  const run = async (action: () => Promise<void>) => {
    setError(null);
    setNotice(null);
    setBusy(true);
    try {
      await action();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
      await onRefresh();
    }
  };

  const control = (action: "stop" | "restart", confirmed = false) => {
    if (!confirmed && info.runningTasks > 0) {
      setConfirm(action);
      return;
    }
    if (action === "stop" && status === "starting") {
      void desktopBridge.daemonStop(true).then(onRefresh).catch((e: unknown) => setError(message(e)));
      return;
    }
    void run(() => action === "stop"
      ? desktopBridge.daemonStop(confirmed)
      : desktopBridge.daemonRestart(confirmed));
  };

  return (
    <section className="mc-desk-section" data-testid="desktop-daemon-panel">
      <div className="mc-desk-section-head">
        <h2>{t("desktop.local.daemonTitle")}</h2>
        <span className="mc-desk-badge">
          {local ? daemonStatusText(status) : t("desktop.status.disabled")}
        </span>
      </div>
      <dl className="mc-desk-daemon-details">
        <dt>{t("desktop.daemon.pid")}</dt>
        <dd>{info.pid ?? "-"}</dd>
        <dt>{t("desktop.daemon.executable")}</dt>
        <dd>{info.executable ?? t("desktop.daemon.notFound")}</dd>
        <dt>{t("desktop.daemon.workDir")}</dt>
        <dd>{info.workDir ?? "-"}</dd>
        <dt>{t("desktop.daemon.config")}</dt>
        <dd>{info.config ?? "-"}</dd>
      </dl>
      {status === "failed" && info.error && (
        <div className="mc-desk-banner mc-desk-banner-danger" role="alert">
          <pre className="mc-desk-daemon-error">{info.error}</pre>
        </div>
      )}
      {error && <p role="alert" className="mc-desk-muted">{error}</p>}
      {notice && <p role="status" className="mc-desk-muted">{notice}</p>}
      <div className="mc-desk-actions">
        {local && status === "running" && (
          <>
            <button type="button" className="mc-desk-btn" disabled={busy} onClick={() => control("restart")}>
              {t("desktop.local.action.restart")}
            </button>
            <button type="button" className="mc-desk-btn" disabled={busy} onClick={() => control("stop")}>
              {t("desktop.local.action.stop")}
            </button>
          </>
        )}
        {local && status === "starting" && (
          <button type="button" className="mc-desk-btn" onClick={() => control("stop", true)}>
            {t("desktop.daemon.cancel")}
          </button>
        )}
        {local && (status === "stopped" || status === "failed") && (
          <button type="button" className="mc-desk-btn-primary" disabled={busy}
            onClick={() => void run(() => desktopBridge.daemonStart())}>
            {status === "failed" ? t("desktop.settings.switchRetry") : t("desktop.local.action.start")}
          </button>
        )}
        <button type="button" className="mc-desk-btn" onClick={() => setShowLogs(!showLogs)}>
          {showLogs ? t("desktop.daemon.hideLogs") : t("desktop.local.action.logs")}
        </button>
        <button type="button" className="mc-desk-btn"
          onClick={() => void run(async () => {
            setNotice(await desktopBridge.daemonCheckExecutable());
          })}>
          {t("desktop.daemon.check")}
        </button>
        <button type="button" className="mc-desk-btn" onClick={() => setEdit({ ...info.settings })}>
          {t("desktop.daemon.configure")}
        </button>
      </div>
      {edit && (
        <div className="mc-desk-daemon-form">
          {(["executable", "workDir", "config"] as const).map((key) => (
            <label key={key}>
              {t("desktop.daemon." + key)}
              <input
                type="text"
                value={edit[key] ?? ""}
                placeholder={t("desktop.daemon.defaultPath")}
                onChange={(e) => setEdit({ ...edit, [key]: e.target.value })}
              />
            </label>
          ))}
          <p className="mc-desk-hint">{t("desktop.daemon.restartHint")}</p>
          <div className="mc-desk-actions">
            <button type="button" className="mc-desk-btn-primary" disabled={busy}
              onClick={() => void run(async () => {
                await desktopBridge.daemonConfigure(edit);
                setEdit(null);
              })}>
              {t("desktop.daemon.save")}
            </button>
            <button type="button" className="mc-desk-btn" onClick={() => setEdit(null)}>
              {t("desktop.daemon.cancel")}
            </button>
          </div>
        </div>
      )}
      {showLogs && (
        <pre className="mc-desk-daemon-logs" data-testid="desktop-daemon-logs">
          {logs.length ? logs.join("\n") : t("desktop.daemon.noLogs")}
        </pre>
      )}
      {confirm && (
        <div className="mc-desk-modal-backdrop" role="alertdialog" aria-modal="true">
          <div className="mc-desk-modal">
            <h3>{t("desktop.daemon.stopConfirm")}</h3>
            <p>{t("desktop.daemon.stopConfirmBody", { count: String(info.runningTasks) })}</p>
            <div className="mc-desk-actions">
              <button type="button" className="mc-desk-btn" autoFocus onClick={() => setConfirm(null)}>
                {t("desktop.daemon.cancel")}
              </button>
              <button type="button" className="mc-desk-btn-primary" onClick={() => {
                const action = confirm;
                setConfirm(null);
                control(action, true);
              }}>
                {t("desktop.daemon.confirm")}
              </button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
