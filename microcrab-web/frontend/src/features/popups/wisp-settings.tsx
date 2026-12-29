import { useEffect, useRef, useState } from "react";
import {
  clearWispConfig,
  normalizeWispEndpoint,
  readWispConfig,
  saveWispConfig,
  validateWispConfig,
  type WispVersion,
} from "../../client/wisp-config";
import { t } from "../../i18n";
import { SegmentedControl } from "../../ui/SegmentedControl";

type NetworkMode = WispVersion | "browser";
type ProbeState = "testing" | "connected" | "upgrade" | "negotiation" | "authentication" | "mixedContent";

export function WispSettings() {
  const [initial] = useState(() => {
    try {
      return { config: readWispConfig(), invalid: false };
    } catch {
      return { config: null, invalid: true };
    }
  });
  const [endpoint, setEndpoint] = useState(initial.config?.endpoint ?? "");
  const [mode, setMode] = useState<NetworkMode>(initial.config?.version ?? "browser");
  const [username, setUsername] = useState(initial.config?.credentials?.username ?? "");
  const [password, setPassword] = useState(initial.config?.credentials?.password ?? "");
  const [active, setActive] = useState(initial.config);
  const [error, setError] = useState(initial.invalid);
  const [probeState, setProbeState] = useState<ProbeState | null>(null);
  const probe = useRef<AbortController | null>(null);
  useEffect(() => () => probe.current?.abort(), []);

  function draftChanged() {
    probe.current?.abort();
    probe.current = null;
    setProbeState(null);
    setError(false);
  }

  function editEndpoint(value: string) {
    draftChanged();
    // Credentials follow the normalized address, including its path.
    let same = false;
    try {
      same = normalizeWispEndpoint(value) === normalizeWispEndpoint(endpoint);
    } catch {
      // An incomplete endpoint cannot retain credentials for a previous proxy.
    }
    if (!same) {
      setUsername("");
      setPassword("");
    }
    setEndpoint(value);
  }

  const credentials = mode === "2" ? { username, password } : undefined;
  function save() {
    draftChanged();
    try {
      if (mode === "browser") {
        clearWispConfig();
        setActive(null);
        setEndpoint("");
        setUsername("");
        setPassword("");
      } else {
        const config = saveWispConfig(endpoint, mode, credentials);
        setActive(config);
        setEndpoint(config.endpoint);
        setUsername(config.credentials?.username ?? "");
        setPassword(config.credentials?.password ?? "");
      }
    } catch {
      setError(true);
    }
  }

  async function runProbe() {
    if (mode === "browser") return;
    draftChanged();
    const controller = new AbortController();
    probe.current = controller;
    try {
      const config = validateWispConfig(endpoint, mode, credentials);
      setProbeState("testing");
      const { testWispConnection, WispHandshakeError } = await import("../../client/wisp-http");
      try {
        await testWispConnection(config, controller.signal);
        if (probe.current === controller) setProbeState("connected");
      } catch (error) {
        if (!controller.signal.aborted && probe.current === controller) {
          setProbeState(error instanceof WispHandshakeError ? error.stage : "upgrade");
        }
      }
    } catch {
      if (!controller.signal.aborted && probe.current === controller) {
        setProbeState(null);
        setError(true);
      }
    } finally {
      if (probe.current === controller) probe.current = null;
    }
  }

  return (
    <form
      className="settings-card"
      aria-labelledby="plugin-wisp-heading"
      onSubmit={(event) => {
        event.preventDefault();
        save();
      }}
    >
      <div className="plugin-network-settings-heading">
        <div id="plugin-wisp-heading" className="settings-card-title">{t("wisp.title")}</div>
        <SegmentedControl<NetworkMode>
          label={t("wisp.version")}
          value={mode}
          onChange={(value) => {
            draftChanged();
            setMode(value);
          }}
          options={[
            { value: "1", label: "Wisp v1" },
            { value: "2", label: "Wisp v2" },
            { value: "browser", label: t("wisp.browser") },
          ]}
        />
      </div>
      <p id="plugin-wisp-help" className="settings-description">{t("wisp.help")}</p>
      {mode !== "browser" && (
        <p className="settings-input-hint" role="note" data-testid="wisp-open-boundary-hint">
          {t("wisp.openBoundaryHint")}
        </p>
      )}
      <div className="settings-form-group">
        {mode !== "browser" && (
          <>
            <label className="settings-form-label" htmlFor="plugin-wisp-endpoint">{t("wisp.endpoint")}</label>
            <input id="plugin-wisp-endpoint" className="settings-input" value={endpoint}
              onChange={(event) => editEndpoint(event.target.value)} autoComplete="off" spellCheck={false}
              placeholder="https://proxy.example/wisp/" aria-invalid={error || undefined}
              aria-describedby={error ? "plugin-wisp-help plugin-wisp-error" : "plugin-wisp-help"} />
          </>
        )}
        {mode === "2" && (
          <>
            <label className="settings-form-label" htmlFor="plugin-wisp-username">{t("wisp.username")}</label>
            <input id="plugin-wisp-username" className="settings-input" value={username}
              onChange={(event) => { draftChanged(); setUsername(event.target.value); }}
              autoComplete="off" spellCheck={false} aria-invalid={error || undefined}
              aria-describedby={error ? "plugin-wisp-auth-hint plugin-wisp-error" : "plugin-wisp-auth-hint"} />
            <label className="settings-form-label" htmlFor="plugin-wisp-password">{t("wisp.password")}</label>
            <input id="plugin-wisp-password" type="password" className="settings-input" value={password}
              onChange={(event) => { draftChanged(); setPassword(event.target.value); }}
              autoComplete="off" aria-describedby="plugin-wisp-auth-hint" />
            <p id="plugin-wisp-auth-hint" className="settings-input-hint">{t("wisp.authHint")}</p>
          </>
        )}
        {error && <p id="plugin-wisp-error" role="alert" className="settings-field-error">{t("wisp.error")}</p>}
        <div className="settings-actions-row">
          <button type="submit" className="primary-btn" disabled={mode !== "browser" && !endpoint.trim()}>{t("wisp.save")}</button>
          {mode !== "browser" && <button type="button" className="ghost-btn" disabled={!endpoint.trim()} onClick={() => void runProbe()}>{t("wisp.test")}</button>}
        </div>
        {probeState && <p className="settings-input-hint" role="status" aria-label={t("wisp.test")}>{t(`wisp.probe.${probeState}`)}</p>}
        <p className="settings-input-hint" role="status" aria-label={t("wisp.active")}>
          {active
            ? t(active.credentials ? "wisp.configuredWithAuth" : "wisp.configured", { version: active.version })
            : t("wisp.direct")}
        </p>
      </div>
    </form>
  );
}
