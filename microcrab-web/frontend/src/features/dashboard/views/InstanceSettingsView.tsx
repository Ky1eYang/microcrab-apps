import { useCallback, useEffect, useId, useRef, useState, type FormEvent } from "react";
import {
  fetchInstanceSettings,
  fetchInstanceStatus,
  repairInstanceStorage,
  replaceInstanceOidcPolicy,
  retestInstanceStorage,
  startInstanceOidcPolicyTest,
  updateInstanceSettings,
  type InstanceSettingsDto,
  type InstanceStatusDto,
} from "../../../client/instance";
import { isPlainLanHttp } from "../../../client/setup";
import { t } from "../../../i18n";

export function InstanceSettingsView({
  apiBase,
  refreshSignal = 0,
  onUnauthorized,
}: {
  apiBase: string;
  refreshSignal?: number;
  onUnauthorized?: () => void;
}) {
  const formId = useId();
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [status, setStatus] = useState<InstanceStatusDto | null>(null);
  const [settings, setSettings] = useState<InstanceSettingsDto | null>(null);

  const [publicOrigin, setPublicOrigin] = useState("");
  const [cookieSecure, setCookieSecure] = useState(false);
  const [oidcClientId, setOidcClientId] = useState("");
  const [oidcSecretMode, setOidcSecretMode] = useState<
    "unchanged" | "replace" | "remove"
  >("unchanged");
  const oidcSecretRef = useRef<HTMLInputElement>(null);

  const [policyClaimName, setPolicyClaimName] = useState("groups");
  const [policyGroups, setPolicyGroups] = useState("");
  const [policyEvidenceId, setPolicyEvidenceId] = useState("");
  const [policyTestUrl, setPolicyTestUrl] = useState("");

  const [pgMaxConns, setPgMaxConns] = useState("10");
  const [pgRequireTls, setPgRequireTls] = useState(true);
  const pgUrlRef = useRef<HTMLInputElement>(null);
  const [storageNote, setStorageNote] = useState("");
  const requestSeqRef = useRef(0);
  const mutationSeqRef = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);

  const clearSecrets = useCallback(() => {
    if (oidcSecretRef.current) oidcSecretRef.current.value = "";
    if (pgUrlRef.current) pgUrlRef.current.value = "";
  }, []);

  const clearPrivilegedState = useCallback(() => {
    clearSecrets();
    setStatus(null);
    setSettings(null);
    setNotice("");
    setStorageNote("");
    setPublicOrigin("");
    setCookieSecure(false);
    setOidcClientId("");
    setOidcSecretMode("unchanged");
    setPolicyClaimName("groups");
    setPolicyGroups("");
    setPolicyEvidenceId("");
    setPolicyTestUrl("");
  }, [clearSecrets]);

  const invalidateReadsAndClear = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    requestSeqRef.current += 1;
    setLoading(false);
    clearPrivilegedState();
  }, [clearPrivilegedState]);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++requestSeqRef.current;
    setLoading(true);
    setError("");
    let unauthorizedNotified = false;
    let denialMessage: string | null = null;
    const notifyUnauthorizedOnce = () => {
      if (
        unauthorizedNotified ||
        controller.signal.aborted ||
        seq !== requestSeqRef.current
      ) {
        return;
      }
      unauthorizedNotified = true;
      onUnauthorized?.();
    };
    const observeRead = <
      T extends { ok: boolean; error?: { status: number; message: string } },
    >(
      promise: Promise<T>,
    ): Promise<T> =>
      promise.then((res) => {
        if (controller.signal.aborted || seq !== requestSeqRef.current) {
          return res;
        }
        if (!res.ok && (res.error?.status === 401 || res.error?.status === 403)) {
          if (denialMessage === null) {
            denialMessage = res.error.message;
            clearPrivilegedState();
            setError(denialMessage);
            setLoading(false);
          }
          if (res.error.status === 401) {
            notifyUnauthorizedOnce();
          }
        }
        return res;
      });
    try {
      const [stOut, cfgOut] = await Promise.allSettled([
        observeRead(fetchInstanceStatus(apiBase, controller.signal)),
        observeRead(fetchInstanceSettings(apiBase, controller.signal)),
      ]);
      if (controller.signal.aborted || seq !== requestSeqRef.current) return;
      const stRes = stOut.status === "fulfilled" ? stOut.value : null;
      const cfgRes = cfgOut.status === "fulfilled" ? cfgOut.value : null;
      if (!stRes?.ok || !cfgRes?.ok) {
        clearPrivilegedState();
        if (denialMessage !== null) {
          setError(denialMessage);
          return;
        }
        const failed =
          stRes && !stRes.ok
            ? stRes.error
            : cfgRes && !cfgRes.ok
              ? cfgRes.error
              : null;
        setError(failed ? failed.message : t("instance.error.loadFailed"));
        return;
      }
      setStatus(stRes.data);
      setSettings(cfgRes.data);
      setPublicOrigin(cfgRes.data.public_origin ?? cfgRes.data.server_origin);
      setCookieSecure(cfgRes.data.cookie_secure);
      if (cfgRes.data.oidc) {
        setOidcClientId(cfgRes.data.oidc.client_id);
        setPolicyClaimName(cfgRes.data.oidc.claim_name);
        setPolicyGroups(cfgRes.data.oidc.admin_groups.join(", "));
      } else {
        setOidcClientId("");
        setPolicyTestUrl("");
      }
      const target = cfgRes.data.binding?.target;
      if (target && typeof target.max_conns === "number") {
        setPgMaxConns(String(target.max_conns));
      }
      if (target && typeof target.require_tls === "boolean") {
        setPgRequireTls(target.require_tls);
      }
    } finally {
      if (seq === requestSeqRef.current) {
        setLoading(false);
      }
    }
  }, [apiBase, clearPrivilegedState, onUnauthorized]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      mutationSeqRef.current += 1;
      abortRef.current?.abort();
      requestSeqRef.current += 1;
      clearPrivilegedState();
    };
  }, [clearPrivilegedState]);

  useEffect(() => {
    void load();
    return () => {
      abortRef.current?.abort();
    };
  }, [load, refreshSignal]);

  const handleSaveSettings = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!settings) return;
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setNotice("");
    setBusy(true);
    const newSecret = oidcSecretRef.current?.value ?? "";
    if (oidcSecretRef.current) oidcSecretRef.current.value = "";
    try {
      const res = await updateInstanceSettings(apiBase, {
        operation_id: crypto.randomUUID(),
        expected_revision: settings.revision,
        public_origin: publicOrigin.trim(),
        cookie_secure: cookieSecure,
        ...(settings.oidc
          ? {
              oidc_client_id: oidcClientId.trim(),
              oidc_secret_mode: oidcSecretMode,
              ...(oidcSecretMode === "replace" && newSecret
                ? { oidc_client_secret: newSecret }
                : {}),
            }
          : {}),
      });
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          invalidateReadsAndClear();
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setOidcSecretMode("unchanged");
      setNotice(t("instance.settings.savedRestart"));
      await load();
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      clearPrivilegedState();
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  const handleRetest = async () => {
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setStorageNote("");
    setBusy(true);
    const candidateUrl = pgUrlRef.current?.value.trim() ?? "";
    if (pgUrlRef.current) pgUrlRef.current.value = "";
    try {
      const isPg = status?.binding?.backend_kind === "postgres";
      const res = await retestInstanceStorage(
        apiBase,
        isPg
          ? {
              ...(candidateUrl ? { postgres_url: candidateUrl } : {}),
              postgres_max_conns: Number.parseInt(pgMaxConns, 10) || 10,
              require_tls: pgRequireTls,
            }
          : {},
      );
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          invalidateReadsAndClear();
        }
        const reason =
          typeof res.data?.reason === "string" ? `: ${res.data.reason}` : "";
        setError(`${res.error.message}${reason}`);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setStorageNote(
        t("instance.storage.retestPassed", {
          classification: res.data.classification,
        }),
      );
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      clearPrivilegedState();
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  const handleRepair = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!status?.binding) return;
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setStorageNote("");
    setBusy(true);
    const candidateUrl = pgUrlRef.current?.value.trim() ?? "";
    if (pgUrlRef.current) pgUrlRef.current.value = "";
    try {
      const isPg = status.binding.backend_kind === "postgres";
      const res = await repairInstanceStorage(apiBase, {
        operation_id: crypto.randomUUID(),
        expected_binding_revision: status.binding.revision,
        ...(isPg
          ? {
              ...(candidateUrl ? { postgres_url: candidateUrl } : {}),
              postgres_max_conns: Number.parseInt(pgMaxConns, 10) || 10,
              require_tls: pgRequireTls,
            }
          : {}),
      });
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          invalidateReadsAndClear();
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setStorageNote(t("instance.storage.repairedRestart"));
      await load();
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      clearPrivilegedState();
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  const handleTestPolicy = async () => {
    const policyRev = settings?.oidc?.policy_revision;
    if (!policyRev) return;
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setNotice("");
    setPolicyTestUrl("");
    setBusy(true);
    try {
      const groups = policyGroups
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const res = await startInstanceOidcPolicyTest(apiBase, {
        expected_revision: policyRev,
        claim_name: policyClaimName.trim(),
        admin_groups: groups,
      });
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          invalidateReadsAndClear();
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setPolicyTestUrl(res.data.authorize_url);
      window.open(res.data.authorize_url, "_blank", "noopener,noreferrer");
      setNotice(t("instance.oidc.testStarted"));
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      clearPrivilegedState();
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  const handleReplacePolicy = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const policyRev = settings?.oidc?.policy_revision;
    if (!policyRev) return;
    const mutSeq = ++mutationSeqRef.current;
    setError("");
    setNotice("");
    setBusy(true);
    try {
      const groups = policyGroups
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const res = await replaceInstanceOidcPolicy(apiBase, {
        operation_id: crypto.randomUUID(),
        expected_revision: policyRev,
        evidence_id: policyEvidenceId.trim(),
        claim_name: policyClaimName.trim(),
        admin_groups: groups,
      });
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.status === 403) {
          invalidateReadsAndClear();
        }
        setError(res.error.message);
        if (res.error.status === 401) onUnauthorized?.();
        return;
      }
      setPolicyEvidenceId("");
      setPolicyTestUrl("");
      setNotice(t("instance.oidc.policyReplaced", { revision: String(res.data.revision) }));
      await load();
    } catch {
      if (!mountedRef.current || mutSeq !== mutationSeqRef.current) return;
      clearPrivilegedState();
      setError(t("instance.error.loadFailed"));
    } finally {
      if (mountedRef.current && mutSeq === mutationSeqRef.current) setBusy(false);
    }
  };

  return (
    <div className="sb-view-container" data-testid="instance-settings-view">
      {loading && !status ? (
        <div className="sb-card p-6 text-xs text-neutral-400" role="status">
          {t("instance.loading")}
        </div>
      ) : null}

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
      {status?.degraded ? (
        <div
          className="inline-notice"
          role="alert"
          data-tone="danger"
          data-testid="instance-degraded-banner"
        >
          <strong>{t("instance.status.degradedTitle")}</strong>{" "}
          {status.business_state.message}
        </div>
      ) : null}
      {status?.restart_required ? (
        <p className="inline-notice" role="status" data-tone="warn">
          {t("instance.status.restartRequired")}
        </p>
      ) : null}

      {status ? (
        <section className="sb-card p-4" aria-labelledby={`${formId}-status`}>
          <h2 id={`${formId}-status`} className="text-sm font-semibold">
            {t("instance.status.title")}
          </h2>
          <dl className="setup-summary">
            <dt>{t("instance.status.liveness")}</dt>
            <dd>{status.liveness}</dd>
            <dt>{t("instance.status.businessState")}</dt>
            <dd>{status.business_state.state}</dd>
            <dt>{t("instance.status.authority")}</dt>
            <dd>{status.authority_kind ?? "—"}</dd>
            <dt>{t("instance.status.dataDir")}</dt>
            <dd className="monospace-text">{status.data_dir}</dd>
          </dl>
        </section>
      ) : null}

      {settings ? (
        <section className="sb-card p-4" aria-labelledby={`${formId}-conn`}>
          <h2 id={`${formId}-conn`} className="text-sm font-semibold">
            {t("instance.settings.title")}
          </h2>
          <p className="inline-notice" role="note" data-tone="warn">
            {t("setup.origin.vaultWarning")}
          </p>
          {isPlainLanHttp(publicOrigin) ? (
            <p className="inline-notice" role="note" data-tone="warn">
              {t("auth.lanHttpNotice")}
            </p>
          ) : null}
          <form method="post" className="setup-form" onSubmit={handleSaveSettings}>
            <div className="setup-field">
              <label htmlFor={`${formId}-origin`}>{t("setup.origin.label")}</label>
              <input
                id={`${formId}-origin`}
                type="url"
                value={publicOrigin}
                onChange={(e) => setPublicOrigin(e.target.value)}
                required
              />
            </div>
            <label className="setup-radio-row">
              <input
                type="checkbox"
                checked={cookieSecure}
                onChange={(e) => setCookieSecure(e.target.checked)}
              />
              <span>{t("instance.settings.cookieSecure")}</span>
            </label>

            {settings.oidc ? (
              <>
                <div className="setup-field">
                  <span className="setup-help">
                    {t("instance.oidc.issuerReadonly")}:{" "}
                    <span className="monospace-text">{settings.oidc.issuer}</span>
                  </span>
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-cid`}>{t("setup.oidc.clientId")}</label>
                  <input
                    id={`${formId}-cid`}
                    type="text"
                    value={oidcClientId}
                    onChange={(e) => setOidcClientId(e.target.value)}
                    required
                  />
                </div>
                <fieldset className="setup-fieldset">
                  <legend>{t("instance.oidc.secretModeLegend")}</legend>
                  {(["unchanged", "replace", "remove"] as const).map((mode) => (
                    <label key={mode} className="setup-radio-row">
                      <input
                        type="radio"
                        name="oidc_secret_mode"
                        checked={oidcSecretMode === mode}
                        onChange={() => {
                          if (oidcSecretRef.current) oidcSecretRef.current.value = "";
                          setOidcSecretMode(mode);
                        }}
                      />
                      <span>{t(`instance.oidc.secretMode.${mode}`)}</span>
                    </label>
                  ))}
                  {oidcSecretMode === "replace" ? (
                    <div className="setup-field">
                      <label htmlFor={`${formId}-csec`}>
                        {t("setup.oidc.clientSecret")}
                      </label>
                      <input
                        ref={oidcSecretRef}
                        id={`${formId}-csec`}
                        type="password"
                        autoComplete="off"
                        required
                      />
                    </div>
                  ) : null}
                </fieldset>
              </>
            ) : null}

            <div className="auth-actions">
              <button
                type="submit"
                className="primary-btn"
                disabled={busy}
                data-testid="instance-settings-save"
              >
                {t("instance.settings.save")}
              </button>
            </div>
          </form>
        </section>
      ) : null}

      {settings?.oidc?.policy_revision ? (
        <section className="sb-card p-4" aria-labelledby={`${formId}-policy`}>
          <h2 id={`${formId}-policy`} className="text-sm font-semibold">
            {t("instance.oidc.policyTitle")}
          </h2>
          <form method="post" className="setup-form" onSubmit={handleReplacePolicy}>
            <div className="setup-field">
              <label htmlFor={`${formId}-claim`}>{t("setup.oidc.claimName")}</label>
              <input
                id={`${formId}-claim`}
                type="text"
                value={policyClaimName}
                onChange={(e) => setPolicyClaimName(e.target.value)}
                required
              />
            </div>
            <div className="setup-field">
              <label htmlFor={`${formId}-groups`}>{t("setup.oidc.adminGroups")}</label>
              <input
                id={`${formId}-groups`}
                type="text"
                value={policyGroups}
                onChange={(e) => setPolicyGroups(e.target.value)}
                required
              />
            </div>
            <div className="setup-field">
              <label htmlFor={`${formId}-evid`}>{t("setup.oidc.evidenceId")}</label>
              <input
                id={`${formId}-evid`}
                type="text"
                value={policyEvidenceId}
                onChange={(e) => setPolicyEvidenceId(e.target.value)}
                required
              />
            </div>
            <div className="auth-actions">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={handleTestPolicy}
              >
                {t("instance.oidc.testPolicy")}
              </button>
              <button type="submit" className="primary-btn" disabled={busy}>
                {t("instance.oidc.replacePolicy")}
              </button>
            </div>
            {policyTestUrl ? (
              <p className="setup-help">
                <a href={policyTestUrl} target="_blank" rel="noopener noreferrer">
                  {t("instance.oidc.openTestLink")}
                </a>
              </p>
            ) : null}
          </form>
        </section>
      ) : null}

      {status?.binding ? (
        <section className="sb-card p-4" aria-labelledby={`${formId}-storage`}>
          <h2 id={`${formId}-storage`} className="text-sm font-semibold">
            {t("instance.storage.title")}
          </h2>
          <p className="setup-help monospace-text">
            {status.binding.backend_kind} · rev {status.binding.revision}
          </p>
          <form method="post" className="setup-form" onSubmit={handleRepair}>
            {status.binding.backend_kind === "postgres" ? (
              <>
                <div className="setup-field">
                  <label htmlFor={`${formId}-pgurl`}>
                    {t("instance.storage.pgUrlOptional")}
                  </label>
                  <input
                    ref={pgUrlRef}
                    id={`${formId}-pgurl`}
                    type="password"
                    autoComplete="off"
                  />
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-pgpool`}>
                    {t("setup.storage.pgMaxConns")}
                  </label>
                  <input
                    id={`${formId}-pgpool`}
                    type="text"
                    inputMode="numeric"
                    value={pgMaxConns}
                    onChange={(e) => setPgMaxConns(e.target.value)}
                  />
                </div>
                <label className="setup-radio-row">
                  <input
                    type="checkbox"
                    checked={pgRequireTls}
                    onChange={(e) => setPgRequireTls(e.target.checked)}
                  />
                  <span>{t("setup.storage.pgRequireTls")}</span>
                </label>
              </>
            ) : null}
            <div className="auth-actions">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={handleRetest}
                data-testid="instance-storage-retest"
              >
                {t("instance.storage.retest")}
              </button>
              <button
                type="submit"
                className="primary-btn"
                disabled={busy}
                data-testid="instance-storage-repair"
              >
                {t("instance.storage.repair")}
              </button>
            </div>
            {storageNote ? (
              <p className="setup-help" role="status">
                {storageNote}
              </p>
            ) : null}
          </form>
        </section>
      ) : null}
    </div>
  );
}
