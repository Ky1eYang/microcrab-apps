import { useCallback, useEffect, useId, useRef, useState, type FormEvent } from "react";
import {
  applySetup,
  claimLocalIdentity,
  commitDraftOidc,
  discoverDraftOidc,
  fetchSetupOperation,
  fetchSetupReview,
  fetchSetupStatus,
  isPlainLanHttp,
  newSetupOperationId,
  testSetupProvider,
  testSetupStorage,
  type SetupDraftSummary,
  type SetupResourceEntry,
  type SetupReviewResponse,
  type SetupStatusResponse,
} from "./client/setup";
import { t } from "./i18n";
import "./styles/auth-transition.css";

const PENDING_APPLY_OP_KEY = "microcrab.setup.apply-op.v1";

function readPendingApplyOp(): string | null {
  try {
    const val = sessionStorage.getItem(PENDING_APPLY_OP_KEY);
    return val && /^[0-9a-f-]{36}$/i.test(val) ? val : null;
  } catch {
    return null;
  }
}

function savePendingApplyOp(opId: string | null) {
  try {
    if (opId) sessionStorage.setItem(PENDING_APPLY_OP_KEY, opId);
    else sessionStorage.removeItem(PENDING_APPLY_OP_KEY);
  } catch {
    // Non-secret operation ID only; ignore restricted storage.
  }
}

function shortRevision(rev: string | null): string {
  if (!rev) return "—";
  return rev.length > 16 ? rev.slice(0, 16) : rev;
}

function buildPostgresUrl(fields: {
  host: string;
  port: string;
  database: string;
  username: string;
  password: string;
  requireTls: boolean;
}): string {
  const rawHost = fields.host.trim();
  const host =
    rawHost.includes(":") && !rawHost.startsWith("[")
      ? `[${rawHost}]`
      : rawHost;
  const port = fields.port.trim() || "5432";
  const db = fields.database.trim();
  const user = encodeURIComponent(fields.username.trim());
  const pass = encodeURIComponent(fields.password);
  const auth = fields.password ? `${user}:${pass}@` : user ? `${user}@` : "";
  const ssl = fields.requireTls ? "?sslmode=require" : "";
  return `postgres://${auth}${host}:${port}/${encodeURIComponent(db)}${ssl}`;
}

export interface SetupWizardProps {
  apiBase: string;
  initialStatus: SetupStatusResponse;
  onRequireLogin: (reason: "initialized" | "oidc_requires_login") => void;
  onComplete: () => void;
}

type WizardStep = "identity" | "storage_provider" | "review" | "apply";

export function SetupWizard({
  apiBase,
  initialStatus,
  onRequireLogin,
  onComplete,
}: SetupWizardProps) {
  const formId = useId();
  const initialStep: WizardStep =
    initialStatus.phase === "draft"
      ? "identity"
      : initialStatus.phase === "applying"
        ? "apply"
        : "storage_provider";

  const [step, setStep] = useState<WizardStep>(initialStep);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [draft, setDraft] = useState<SetupDraftSummary | null>(
    initialStatus.draft ?? null,
  );
  const [resources, setResources] = useState<SetupResourceEntry[]>(
    initialStatus.resources?.resources ?? [],
  );
  const [warnings, setWarnings] = useState<string[]>(
    initialStatus.resources?.warnings ?? [],
  );
  const [blockingReasons, setBlockingReasons] = useState<string[]>(
    initialStatus.resources?.blocking_reasons ?? [],
  );
  const [reviewData, setReviewData] = useState<SetupReviewResponse | null>(null);
  const [applyOpId, setApplyOpId] = useState<string>(() => {
    if (initialStatus.phase === "draft") {
      savePendingApplyOp(null);
      return newSetupOperationId();
    }
    return (
      initialStatus.draft?.pending_apply_operation_id ??
      readPendingApplyOp() ??
      newSetupOperationId()
    );
  });
  const [applyStatus, setApplyStatus] = useState<string>("");

  // Step 1: Origin + Identity choice (no secrets in React state)
  const [publicOrigin, setPublicOrigin] = useState(
    () =>
      initialStatus.draft?.public_origin ??
      initialStatus.server_origin ??
      (typeof location !== "undefined" ? location.origin : "http://127.0.0.1:4096"),
  );
  const [identityMode, setIdentityMode] = useState<"local" | "oidc">("local");
  const [localUsername, setLocalUsername] = useState("admin");
  const [localDisplayName, setLocalDisplayName] = useState("");
  const [showLocalPw, setShowLocalPw] = useState(false);
  const [showLocalConfirmPw, setShowLocalConfirmPw] = useState(false);
  const [localPwInvalid, setLocalPwInvalid] = useState(false);
  const [localConfirmInvalid, setLocalConfirmInvalid] = useState(false);
  const localPwRef = useRef<HTMLInputElement>(null);
  const localConfirmRef = useRef<HTMLInputElement>(null);

  // OIDC fields (client_secret stays uncontrolled ref)
  const [oidcIssuer, setOidcIssuer] = useState("");
  const [oidcClientId, setOidcClientId] = useState("");
  const [oidcTokenAuth, setOidcTokenAuth] = useState<
    "client_secret_post" | "client_secret_basic"
  >("client_secret_post");
  const [oidcClaimName, setOidcClaimName] = useState("groups");
  const [oidcAdminGroups, setOidcAdminGroups] = useState("");
  const [oidcAllowHttpLoopback, setOidcAllowHttpLoopback] = useState(false);
  const [oidcAuthorizeUrl, setOidcAuthorizeUrl] = useState<string | null>(null);
  const [oidcEvidenceId, setOidcEvidenceId] = useState("");
  const oidcSecretRef = useRef<HTMLInputElement>(null);

  // Step 2: Storage & Shared Provider (passwords/API keys stay uncontrolled refs)
  const [storageBackend, setStorageBackend] = useState<
    "sqlite" | "file" | "postgres"
  >(() => initialStatus.draft?.storage.backend ?? "sqlite");
  const [pgHost, setPgHost] = useState("127.0.0.1");
  const [pgPort, setPgPort] = useState("5432");
  const [pgDatabase, setPgDatabase] = useState("microcrab");
  const [pgSchema, setPgSchema] = useState("public");
  const [pgUsername, setPgUsername] = useState("");
  const [pgMaxConns, setPgMaxConns] = useState("10");
  const [pgRequireTls, setPgRequireTls] = useState(true);
  const pgPasswordRef = useRef<HTMLInputElement>(null);
  const [storageResult, setStorageResult] = useState<string>("");

  const [providerMode, setProviderMode] = useState<"skip" | "configured">(
    () => initialStatus.draft?.provider.mode ?? "skip",
  );
  const [providerId, setProviderId] = useState("default");
  const [providerProtocol, setProviderProtocol] = useState("openai");
  const [providerAuth, setProviderAuth] = useState("native");
  const [providerEndpoint, setProviderEndpoint] = useState("");
  const [providerModel, setProviderModel] = useState("");
  const providerKeyRef = useRef<HTMLInputElement>(null);
  const [providerResult, setProviderResult] = useState<string>("");
  const mountedRef = useRef(true);
  const checkOpSeqRef = useRef(0);
  const activeOpIdRef = useRef(applyOpId);
  activeOpIdRef.current = applyOpId;

  useEffect(() => {
    const serverPending = initialStatus.draft?.pending_apply_operation_id;
    if (serverPending) {
      setApplyOpId(serverPending);
      savePendingApplyOp(serverPending);
    }
  }, [initialStatus.draft?.pending_apply_operation_id]);

  const clearAllSecretInputs = useCallback(() => {
    if (localPwRef.current) localPwRef.current.value = "";
    if (localConfirmRef.current) localConfirmRef.current.value = "";
    if (oidcSecretRef.current) oidcSecretRef.current.value = "";
    if (pgPasswordRef.current) pgPasswordRef.current.value = "";
    if (providerKeyRef.current) providerKeyRef.current.value = "";
    setShowLocalPw(false);
    setShowLocalConfirmPw(false);
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    document.title = `${t("setup.title")} | microcrab`;
    return () => {
      mountedRef.current = false;
      checkOpSeqRef.current += 1;
      clearAllSecretInputs();
    };
  }, [clearAllSecretInputs]);

  const goToStep = (next: WizardStep) => {
    clearAllSecretInputs();
    setError("");
    setStep(next);
  };

  const lanHttp = isPlainLanHttp(publicOrigin);
  const draftRev = draft?.draft_revision ?? 0;

  const refreshReview = useCallback(async () => {
    setBusy(true);
    setError("");
    try {
      const res = await fetchSetupReview(apiBase);
      if (!res.ok) {
        if (res.error.status === 401 || res.error.code === "already_initialized") {
          onRequireLogin("initialized");
          return;
        }
        setError(res.error.message);
        return;
      }
      setReviewData(res.data);
      setDraft(res.data.draft);
      setResources(res.data.resources);
      setWarnings(res.data.warnings);
      setBlockingReasons(res.data.blocking_reasons);
      if (res.data.draft.pending_apply_operation_id) {
        setApplyOpId(res.data.draft.pending_apply_operation_id);
        savePendingApplyOp(res.data.draft.pending_apply_operation_id);
      }
    } catch {
      setError(t("setup.error.network"));
    } finally {
      setBusy(false);
    }
  }, [apiBase, onRequireLogin]);

  useEffect(() => {
    if (step === "review") {
      void refreshReview();
    }
  }, [step, refreshReview]);

  const handleLocalClaim = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setError("");
    setNotice("");
    const pw = localPwRef.current?.value ?? "";
    const confirmPw = localConfirmRef.current?.value ?? "";
    if (pw.length < 8) {
      setLocalPwInvalid(true);
      setError(t("setup.identity.passwordTooShort"));
      localPwRef.current?.focus();
      return;
    }
    if (pw !== confirmPw) {
      setLocalConfirmInvalid(true);
      setError(t("setup.identity.passwordMismatch"));
      localConfirmRef.current?.focus();
      return;
    }
    setLocalPwInvalid(false);
    setLocalConfirmInvalid(false);
    setBusy(true);
    try {
      const res = await claimLocalIdentity(apiBase, {
        operation_id: newSetupOperationId(),
        username: localUsername.trim(),
        ...(localDisplayName.trim() ? { display_name: localDisplayName.trim() } : {}),
        password: pw,
        public_origin: publicOrigin.trim(),
        cookie_secure: publicOrigin.trim().startsWith("https://"),
      });
      clearAllSecretInputs();
      if (!res.ok) {
        if (res.error.code === "already_initialized") {
          onRequireLogin("initialized");
          return;
        }
        setError(res.error.message);
        return;
      }
      setNotice(t("setup.identity.localClaimed"));
      setStep("storage_provider");
      await refreshReview();
    } catch {
      clearAllSecretInputs();
      setError(t("setup.error.network"));
    } finally {
      setBusy(false);
    }
  };

  const handleOidcDiscover = async () => {
    setError("");
    setNotice("");
    const groups = oidcAdminGroups
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    if (!oidcIssuer.trim() || !oidcClientId.trim() || groups.length === 0) {
      setError(t("setup.oidc.fieldsRequired"));
      return;
    }
    const secret = oidcSecretRef.current?.value ?? "";
    if (oidcSecretRef.current) oidcSecretRef.current.value = "";
    setBusy(true);
    try {
      const res = await discoverDraftOidc(apiBase, {
        issuer: oidcIssuer.trim(),
        client_id: oidcClientId.trim(),
        ...(secret ? { client_secret: secret } : {}),
        token_endpoint_auth_method: oidcTokenAuth,
        claim_name: oidcClaimName.trim() || "groups",
        admin_groups: groups,
        allow_http_loopback: oidcAllowHttpLoopback,
      });
      if (!res.ok) {
        if (res.error.code === "already_initialized") {
          onRequireLogin("initialized");
          return;
        }
        setError(res.error.message);
        return;
      }
      setOidcAuthorizeUrl(res.data.authorize_url);
      setNotice(t("setup.oidc.discoverReady"));
    } catch {
      setError(t("setup.error.network"));
    } finally {
      setBusy(false);
    }
  };

  const handleOidcCommit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setError("");
    if (!oidcEvidenceId.trim()) {
      setError(t("setup.oidc.evidenceRequired"));
      return;
    }
    setBusy(true);
    try {
      const res = await commitDraftOidc(apiBase, {
        operation_id: newSetupOperationId(),
        evidence_id: oidcEvidenceId.trim(),
        public_origin: publicOrigin.trim(),
        cookie_secure: publicOrigin.trim().startsWith("https://"),
      });
      clearAllSecretInputs();
      if (!res.ok) {
        if (res.error.code === "already_initialized") {
          onRequireLogin("initialized");
          return;
        }
        setError(res.error.message);
        return;
      }
      onRequireLogin("oidc_requires_login");
    } catch {
      setError(t("setup.error.network"));
    } finally {
      setBusy(false);
    }
  };

  const handleStorageTest = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setError("");
    setStorageResult("");
    setBusy(true);
    const pgPw = pgPasswordRef.current?.value ?? "";
    if (pgPasswordRef.current) pgPasswordRef.current.value = "";
    try {
      const payload =
        storageBackend === "postgres"
          ? {
              expected_draft_revision: draftRev,
              backend: "postgres" as const,
              postgres_url: buildPostgresUrl({
                host: pgHost,
                port: pgPort,
                database: pgDatabase,
                username: pgUsername,
                password: pgPw,
                requireTls: pgRequireTls,
              }),
              postgres_schema: pgSchema.trim() || "public",
              postgres_max_conns: Number.parseInt(pgMaxConns, 10) || 10,
              require_tls: pgRequireTls,
            }
          : {
              expected_draft_revision: draftRev,
              backend: storageBackend,
            };
      const res = await testSetupStorage(apiBase, payload);
      if (!res.ok) {
        if (res.error.status === 401 || res.error.code === "already_initialized") {
          onRequireLogin("initialized");
          return;
        }
        const nextRev =
          typeof res.data?.draft_revision === "number"
            ? res.data.draft_revision
            : undefined;
        if (nextRev !== undefined) {
          setDraft((prev) =>
            prev
              ? {
                  ...prev,
                  draft_revision: nextRev,
                  storage: {
                    ...prev.storage,
                    backend: storageBackend,
                    checked: false,
                  },
                }
              : prev,
          );
        }
        const probe =
          res.data?.probe && typeof res.data.probe === "object"
            ? (res.data.probe as { classification?: unknown; reason?: unknown })
            : null;
        if (probe) {
          const cls =
            typeof probe.classification === "string"
              ? probe.classification
              : "failed";
          const reason =
            typeof probe.reason === "string" && probe.reason
              ? `: ${probe.reason}`
              : "";
          setError(t("setup.storage.probeFailed", { classification: `${cls}${reason}` }));
        } else {
          setError(res.error.message);
        }
        return;
      }
      setDraft((prev) =>
        prev
          ? {
              ...prev,
              draft_revision: res.data.draft_revision,
              storage: {
                ...prev.storage,
                backend: storageBackend,
                checked: res.data.ok,
              },
            }
          : prev,
      );
      setStorageResult(
        t("setup.storage.probePassed", {
          classification: res.data.probe.classification,
        }),
      );
    } catch {
      setError(t("setup.error.network"));
    } finally {
      setBusy(false);
    }
  };

  const handleProviderTest = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setError("");
    setProviderResult("");
    setBusy(true);
    const apiKey = providerKeyRef.current?.value ?? "";
    if (providerKeyRef.current) providerKeyRef.current.value = "";
    try {
      const payload =
        providerMode === "skip"
          ? { expected_draft_revision: draftRev, mode: "skip" as const }
          : {
              expected_draft_revision: draftRev,
              mode: "configured" as const,
              provider: {
                provider_id: providerId.trim() || "default",
                protocol: providerProtocol,
                auth: providerAuth,
                endpoint: providerEndpoint.trim(),
                model: providerModel.trim(),
              },
              ...(apiKey ? { api_key: apiKey } : {}),
            };
      const res = await testSetupProvider(apiBase, payload);
      if (!res.ok) {
        if (res.error.status === 401 || res.error.code === "already_initialized") {
          onRequireLogin("initialized");
          return;
        }
        const nextRev =
          typeof res.data?.draft_revision === "number"
            ? res.data.draft_revision
            : undefined;
        if (nextRev !== undefined) {
          setDraft((prev) =>
            prev
              ? {
                  ...prev,
                  draft_revision: nextRev,
                  provider: {
                    ...prev.provider,
                    mode: providerMode,
                    checked: false,
                  },
                }
              : prev,
          );
        }
        const detail =
          typeof res.data?.error === "string" && res.data.error
            ? res.data.error
            : res.error.message;
        setError(detail);
        return;
      }
      setDraft((prev) =>
        prev
          ? {
              ...prev,
              draft_revision: res.data.draft_revision,
              provider: {
                ...prev.provider,
                mode: providerMode,
                checked: res.data.ok,
              },
            }
          : prev,
      );
      setProviderResult(
        providerMode === "skip"
          ? t("setup.provider.skippedSaved")
          : t("setup.provider.configuredSaved"),
      );
    } catch {
      setError(t("setup.error.network"));
    } finally {
      setBusy(false);
    }
  };

  const handleApply = async () => {
    setError("");
    setBusy(true);
    const opId = applyOpId;
    savePendingApplyOp(opId);
    try {
      const res = await applySetup(apiBase, {
        operation_id: opId,
        ...(draft ? { expected_draft_revision: draft.draft_revision } : {}),
      });
      if (!res.ok) {
        if (res.error.status === 401 || res.error.code === "already_initialized") {
          onRequireLogin("initialized");
          return;
        }
        if (res.error.resources) setResources(res.error.resources);
        if (res.error.warnings) setWarnings(res.error.warnings);
        if (res.error.blocking_reasons) setBlockingReasons(res.error.blocking_reasons);
        if (res.error.status === 422) {
          savePendingApplyOp(null);
          setStep("review");
          setApplyStatus("blocked");
        } else {
          setStep("apply");
          setApplyStatus("failed");
        }
        setError(res.error.message);
        return;
      }
      savePendingApplyOp(null);
      setApplyStatus("completed");
      onComplete();
    } catch {
      setStep("apply");
      setApplyStatus("uncertain");
      setError(t("setup.apply.uncertain"));
    } finally {
      setBusy(false);
    }
  };

  const handleCheckOperation = async () => {
    const seq = ++checkOpSeqRef.current;
    const opId = applyOpId;
    const isStale = () =>
      !mountedRef.current ||
      seq !== checkOpSeqRef.current ||
      activeOpIdRef.current !== opId;
    setBusy(true);
    setError("");
    try {
      const res = await fetchSetupOperation(apiBase, opId);
      if (isStale()) return;
      if (!res.ok) {
        if (res.error.status === 401 || res.error.code === "already_initialized") {
          onRequireLogin("initialized");
          return;
        }
        setError(res.error.message);
        return;
      }
      setApplyStatus(res.data.status);
      const resultMsg =
        res.data.result && typeof res.data.result === "object"
          ? typeof res.data.result.message === "string" && res.data.result.message
            ? res.data.result.message
            : typeof res.data.result.code === "string" && res.data.result.code
              ? res.data.result.code
              : ""
          : "";
      if ((res.data.status === "failed" || res.data.status === "binding") && resultMsg) {
        setError(resultMsg);
      }
      if (res.data.status === "completed") {
        const live = await fetchSetupStatus(apiBase);
        if (isStale()) return;
        if (live?.ready === true) {
          savePendingApplyOp(null);
          onComplete();
          return;
        }
        savePendingApplyOp(opId);
        setError(t("setup.apply.activationUnavailable"));
      }
    } catch {
      if (!isStale()) setError(t("setup.error.network"));
    } finally {
      if (mountedRef.current && seq === checkOpSeqRef.current) setBusy(false);
    }
  };

  const callbackUrl = `${publicOrigin.replace(/\/$/, "")}/api/auth/callback`;
  const logoutUrl = `${publicOrigin.replace(/\/$/, "")}/api/auth/logout`;

  return (
    <main
      className="auth-page setup-page"
      data-testid="setup-wizard"
      data-step={step}
      aria-labelledby={`${formId}-heading`}
    >
      <section className="setup-content">
        <div className="auth-wordmark">microcrab</div>
        <h1 id={`${formId}-heading`}>{t("setup.title")}</h1>
        <p className="auth-description">{t("setup.subtitle")}</p>

        <nav className="setup-steps" aria-label={t("setup.steps.label")}>
          <span className={step === "identity" ? "setup-step is-active" : "setup-step"}>
            1. {t("setup.steps.identity")}
          </span>
          <span className={step === "storage_provider" ? "setup-step is-active" : "setup-step"}>
            2. {t("setup.steps.storageProvider")}
          </span>
          <span className={step === "review" ? "setup-step is-active" : "setup-step"}>
            3. {t("setup.steps.review")}
          </span>
          <span className={step === "apply" ? "setup-step is-active" : "setup-step"}>
            4. {t("setup.steps.apply")}
          </span>
        </nav>

        <p
          className="inline-notice"
          role="note"
          data-tone="warn"
          data-testid="setup-vault-origin-warning"
        >
          {t("setup.origin.vaultWarning")}
        </p>

        {lanHttp ? (
          <p
            className="inline-notice"
            role="note"
            data-tone="warn"
            data-testid="setup-lan-http-warning"
          >
            {t("auth.lanHttpNotice")}
          </p>
        ) : null}

        {notice ? (
          <p className="inline-notice" role="status" aria-live="polite">
            {notice}
          </p>
        ) : null}

        {error ? (
          <p className="auth-login-error setup-error" role="alert" aria-live="assertive">
            {error}
          </p>
        ) : null}

        {step === "identity" ? (
          <div className="setup-section">
            <div className="setup-field">
              <label htmlFor={`${formId}-origin`}>{t("setup.origin.label")}</label>
              <input
                id={`${formId}-origin`}
                name="public_origin"
                type="url"
                value={publicOrigin}
                onChange={(e) => setPublicOrigin(e.target.value)}
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                required
                aria-describedby={`${formId}-origin-help`}
              />
              <span id={`${formId}-origin-help`} className="setup-help">
                {t("setup.origin.help", { origin: initialStatus.server_origin })}
              </span>
            </div>

            <div className="setup-field" data-testid="setup-data-dir-info">
              <span className="setup-help">
                {t("setup.storage.locationLabel")}:{" "}
                <span className="monospace-text">
                  {initialStatus.data_dir ?? ".microcrab (/data/.microcrab)"}
                </span>
              </span>
            </div>

            <fieldset className="setup-fieldset">
              <legend>{t("setup.identity.methodLegend")}</legend>
              <label className="setup-radio-row">
                <input
                  type="radio"
                  name="identity_mode"
                  value="local"
                  checked={identityMode === "local"}
                  onChange={() => {
                    clearAllSecretInputs();
                    setIdentityMode("local");
                  }}
                />
                <span>{t("setup.identity.localOption")}</span>
              </label>
              <label className="setup-radio-row">
                <input
                  type="radio"
                  name="identity_mode"
                  value="oidc"
                  checked={identityMode === "oidc"}
                  onChange={() => {
                    clearAllSecretInputs();
                    setIdentityMode("oidc");
                  }}
                />
                <span>{t("setup.identity.oidcOption")}</span>
              </label>
            </fieldset>

            {identityMode === "local" ? (
              <form
                method="post"
                className="setup-form"
                onSubmit={handleLocalClaim}
                data-testid="setup-local-form"
              >
                <div className="setup-field">
                  <label htmlFor={`${formId}-user`}>{t("setup.identity.username")}</label>
                  <input
                    id={`${formId}-user`}
                    name="username"
                    type="text"
                    value={localUsername}
                    onChange={(e) => setLocalUsername(e.target.value)}
                    autoComplete="username"
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                    required
                  />
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-display`}>{t("setup.identity.displayName")}</label>
                  <input
                    id={`${formId}-display`}
                    name="display_name"
                    type="text"
                    value={localDisplayName}
                    onChange={(e) => setLocalDisplayName(e.target.value)}
                    autoComplete="name"
                  />
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-pw`}>{t("setup.identity.password")}</label>
                  <div className="setup-password-row">
                    <input
                      ref={localPwRef}
                      id={`${formId}-pw`}
                      name="password"
                      type={showLocalPw ? "text" : "password"}
                      autoComplete="new-password"
                      minLength={8}
                      required
                      aria-invalid={localPwInvalid ? "true" : undefined}
                      aria-describedby={`${formId}-pw-help`}
                      onInput={() => setLocalPwInvalid(false)}
                      onBlur={(e) =>
                        setLocalPwInvalid(e.currentTarget.value.length > 0 && e.currentTarget.value.length < 8)
                      }
                    />
                    <button
                      type="button"
                      className="secondary-btn"
                      aria-pressed={showLocalPw}
                      onClick={() => setShowLocalPw((v) => !v)}
                    >
                      {showLocalPw ? t("setup.secret.hide") : t("setup.secret.show")}
                    </button>
                  </div>
                  <span id={`${formId}-pw-help`} className="setup-help">
                    {t("setup.identity.passwordHelp")}
                  </span>
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-pw2`}>{t("setup.identity.confirmPassword")}</label>
                  <div className="setup-password-row">
                    <input
                      ref={localConfirmRef}
                      id={`${formId}-pw2`}
                      name="confirm_password"
                      type={showLocalConfirmPw ? "text" : "password"}
                      autoComplete="new-password"
                      minLength={8}
                      required
                      aria-invalid={localConfirmInvalid ? "true" : undefined}
                      aria-describedby={localConfirmInvalid ? `${formId}-pw2-err` : undefined}
                      onInput={() => setLocalConfirmInvalid(false)}
                    />
                    <button
                      type="button"
                      className="secondary-btn"
                      aria-pressed={showLocalConfirmPw}
                      onClick={() => setShowLocalConfirmPw((v) => !v)}
                    >
                      {showLocalConfirmPw ? t("setup.secret.hide") : t("setup.secret.show")}
                    </button>
                  </div>
                  {localConfirmInvalid ? (
                    <span id={`${formId}-pw2-err`} className="setup-help" role="alert">
                      {t("setup.identity.passwordMismatch")}
                    </span>
                  ) : null}
                </div>
                <div className="auth-actions">
                  <button
                    type="submit"
                    className="primary-btn"
                    disabled={busy}
                    data-testid="setup-local-submit"
                  >
                    {busy ? t("setup.working") : t("setup.identity.createLocal")}
                  </button>
                </div>
              </form>
            ) : (
              <form
                method="post"
                className="setup-form"
                onSubmit={handleOidcCommit}
                data-testid="setup-oidc-form"
              >
                <div className="setup-field">
                  <label htmlFor={`${formId}-issuer`}>{t("setup.oidc.issuer")}</label>
                  <input
                    id={`${formId}-issuer`}
                    name="issuer"
                    type="url"
                    value={oidcIssuer}
                    onChange={(e) => setOidcIssuer(e.target.value)}
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                    required
                  />
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-cid`}>{t("setup.oidc.clientId")}</label>
                  <input
                    id={`${formId}-cid`}
                    name="client_id"
                    type="text"
                    value={oidcClientId}
                    onChange={(e) => setOidcClientId(e.target.value)}
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                    required
                  />
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-csec`}>{t("setup.oidc.clientSecret")}</label>
                  <input
                    ref={oidcSecretRef}
                    id={`${formId}-csec`}
                    name="client_secret"
                    type="password"
                    autoComplete="off"
                  />
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-tauth`}>{t("setup.oidc.tokenAuthMethod")}</label>
                  <select
                    id={`${formId}-tauth`}
                    name="token_endpoint_auth_method"
                    value={oidcTokenAuth}
                    onChange={(e) =>
                      setOidcTokenAuth(
                        e.target.value === "client_secret_basic"
                          ? "client_secret_basic"
                          : "client_secret_post",
                      )
                    }
                  >
                    <option value="client_secret_post">client_secret_post</option>
                    <option value="client_secret_basic">client_secret_basic</option>
                  </select>
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-claim`}>{t("setup.oidc.claimName")}</label>
                  <input
                    id={`${formId}-claim`}
                    name="claim_name"
                    type="text"
                    value={oidcClaimName}
                    onChange={(e) => setOidcClaimName(e.target.value)}
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                  />
                </div>
                <div className="setup-field">
                  <label htmlFor={`${formId}-groups`}>{t("setup.oidc.adminGroups")}</label>
                  <input
                    id={`${formId}-groups`}
                    name="admin_groups"
                    type="text"
                    value={oidcAdminGroups}
                    onChange={(e) => setOidcAdminGroups(e.target.value)}
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                    required
                  />
                </div>
                <label className="setup-radio-row">
                  <input
                    type="checkbox"
                    checked={oidcAllowHttpLoopback}
                    onChange={(e) => setOidcAllowHttpLoopback(e.target.checked)}
                  />
                  <span>{t("setup.oidc.allowHttpLoopback")}</span>
                </label>
                <p className="setup-help monospace-text">
                  {t("setup.oidc.callbackHint")}: {callbackUrl}
                  <br />
                  {t("setup.oidc.logoutHint")}: {logoutUrl}
                </p>
                <div className="auth-actions">
                  <button
                    type="button"
                    className="secondary-btn"
                    disabled={busy}
                    onClick={handleOidcDiscover}
                  >
                    {t("setup.oidc.discoverButton")}
                  </button>
                </div>
                {oidcAuthorizeUrl ? (
                  <p className="inline-notice" role="status">
                    {t("setup.oidc.openTestLink")}{" "}
                    <a href={oidcAuthorizeUrl} target="_blank" rel="noreferrer">
                      {t("setup.oidc.testSignInLink")}
                    </a>
                  </p>
                ) : null}
                <div className="setup-field">
                  <label htmlFor={`${formId}-evid`}>{t("setup.oidc.evidenceId")}</label>
                  <input
                    id={`${formId}-evid`}
                    name="evidence_id"
                    type="text"
                    value={oidcEvidenceId}
                    onChange={(e) => setOidcEvidenceId(e.target.value)}
                    autoCorrect="off"
                    autoCapitalize="none"
                    spellCheck={false}
                    required
                  />
                </div>
                <div className="auth-actions">
                  <button type="submit" className="primary-btn" disabled={busy}>
                    {busy ? t("setup.working") : t("setup.oidc.commitButton")}
                  </button>
                </div>
              </form>
            )}
          </div>
        ) : null}

        {step === "storage_provider" ? (
          <div className="setup-section">
            <form method="post" className="setup-form" onSubmit={handleStorageTest}>
              <fieldset className="setup-fieldset">
                <legend>{t("setup.storage.legend")}</legend>
                <label className="setup-radio-row">
                  <input
                    type="radio"
                    name="storage_backend"
                    value="sqlite"
                    checked={storageBackend === "sqlite"}
                    onChange={() => {
                      setStorageResult("");
                      setStorageBackend("sqlite");
                    }}
                  />
                  <span>{t("setup.storage.sqliteOption")}</span>
                </label>
                <label className="setup-radio-row">
                  <input
                    type="radio"
                    name="storage_backend"
                    value="postgres"
                    checked={storageBackend === "postgres"}
                    onChange={() => {
                      setStorageResult("");
                      setStorageBackend("postgres");
                    }}
                  />
                  <span>{t("setup.storage.postgresOption")}</span>
                </label>
                <details className="auth-backend-details">
                  <summary className="auth-backend-summary">
                    {t("setup.storage.advanced")}
                  </summary>
                  <div className="auth-backend-panel">
                    <label className="setup-radio-row">
                      <input
                        type="radio"
                        name="storage_backend"
                        value="file"
                        checked={storageBackend === "file"}
                        onChange={() => {
                          setStorageResult("");
                          setStorageBackend("file");
                        }}
                      />
                      <span>{t("setup.storage.fileOption")}</span>
                    </label>
                  </div>
                </details>
              </fieldset>

              {storageBackend === "postgres" ? (
                <div className="setup-subsection">
                  <div className="setup-field">
                    <label htmlFor={`${formId}-pghost`}>{t("setup.storage.pgHost")}</label>
                    <input
                      id={`${formId}-pghost`}
                      name="pg_host"
                      type="text"
                      value={pgHost}
                      onChange={(e) => {
                        setStorageResult("");
                        setPgHost(e.target.value);
                      }}
                      required
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-pgport`}>{t("setup.storage.pgPort")}</label>
                    <input
                      id={`${formId}-pgport`}
                      name="pg_port"
                      type="text"
                      inputMode="numeric"
                      value={pgPort}
                      onChange={(e) => {
                        setStorageResult("");
                        setPgPort(e.target.value);
                      }}
                      required
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-pgdb`}>{t("setup.storage.pgDatabase")}</label>
                    <input
                      id={`${formId}-pgdb`}
                      name="pg_database"
                      type="text"
                      value={pgDatabase}
                      onChange={(e) => {
                        setStorageResult("");
                        setPgDatabase(e.target.value);
                      }}
                      required
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-pgschema`}>{t("setup.storage.pgSchema")}</label>
                    <input
                      id={`${formId}-pgschema`}
                      name="pg_schema"
                      type="text"
                      value={pgSchema}
                      onChange={(e) => {
                        setStorageResult("");
                        setPgSchema(e.target.value);
                      }}
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-pguser`}>{t("setup.storage.pgUsername")}</label>
                    <input
                      id={`${formId}-pguser`}
                      name="pg_username"
                      type="text"
                      value={pgUsername}
                      onChange={(e) => {
                        setStorageResult("");
                        setPgUsername(e.target.value);
                      }}
                      autoComplete="off"
                      required
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-pgpw`}>{t("setup.storage.pgPassword")}</label>
                    <input
                      ref={pgPasswordRef}
                      id={`${formId}-pgpw`}
                      name="pg_password"
                      type="password"
                      autoComplete="off"
                      onChange={() => setStorageResult("")}
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-pgpool`}>{t("setup.storage.pgMaxConns")}</label>
                    <input
                      id={`${formId}-pgpool`}
                      name="pg_max_conns"
                      type="text"
                      inputMode="numeric"
                      value={pgMaxConns}
                      onChange={(e) => {
                        setStorageResult("");
                        setPgMaxConns(e.target.value);
                      }}
                    />
                  </div>
                  <label className="setup-radio-row">
                    <input
                      type="checkbox"
                      checked={pgRequireTls}
                      onChange={(e) => {
                        setStorageResult("");
                        setPgRequireTls(e.target.checked);
                      }}
                    />
                    <span>{t("setup.storage.pgRequireTls")}</span>
                  </label>
                  <p className="setup-help">{t("setup.storage.pgTransportNote")}</p>
                </div>
              ) : null}

              <div className="auth-actions">
                <button
                  type="submit"
                  className="secondary-btn"
                  disabled={busy}
                  data-testid="setup-storage-test"
                >
                  {t("setup.storage.testButton")}
                </button>
                {storageResult ? (
                  <span className="setup-help" role="status">
                    {storageResult}
                  </span>
                ) : null}
              </div>
            </form>

            <form method="post" className="setup-form" onSubmit={handleProviderTest}>
              <fieldset className="setup-fieldset">
                <legend>{t("setup.provider.legend")}</legend>
                <label className="setup-radio-row">
                  <input
                    type="radio"
                    name="provider_mode"
                    value="skip"
                    checked={providerMode === "skip"}
                    onChange={() => {
                      if (providerKeyRef.current) providerKeyRef.current.value = "";
                      setProviderResult("");
                      setProviderMode("skip");
                    }}
                  />
                  <span>{t("setup.provider.skipOption")}</span>
                </label>
                <label className="setup-radio-row">
                  <input
                    type="radio"
                    name="provider_mode"
                    value="configured"
                    checked={providerMode === "configured"}
                    onChange={() => {
                      setProviderResult("");
                      setProviderMode("configured");
                    }}
                  />
                  <span>{t("setup.provider.configureOption")}</span>
                </label>
              </fieldset>

              {providerMode === "configured" ? (
                <div className="setup-subsection">
                  <div className="setup-field">
                    <label htmlFor={`${formId}-prvid`}>{t("setup.provider.id")}</label>
                    <input
                      id={`${formId}-prvid`}
                      name="provider_id"
                      type="text"
                      value={providerId}
                      onChange={(e) => {
                        setProviderResult("");
                        setProviderId(e.target.value);
                      }}
                      required
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-prvproto`}>{t("setup.provider.protocol")}</label>
                    <select
                      id={`${formId}-prvproto`}
                      name="protocol"
                      value={providerProtocol}
                      onChange={(e) => {
                        setProviderResult("");
                        setProviderProtocol(e.target.value);
                      }}
                    >
                      <option value="openai">openai (Responses API)</option>
                      <option value="openai-compatible">openai-compatible (Chat Completions)</option>
                      <option value="anthropic">anthropic</option>
                      <option value="google">google</option>
                    </select>
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-prvauth`}>{t("setup.provider.auth")}</label>
                    <select
                      id={`${formId}-prvauth`}
                      name="auth"
                      value={providerAuth}
                      onChange={(e) => {
                        setProviderResult("");
                        setProviderAuth(e.target.value);
                      }}
                    >
                      <option value="native">native</option>
                      <option value="bearer">bearer</option>
                    </select>
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-prvend`}>{t("setup.provider.endpoint")}</label>
                    <input
                      id={`${formId}-prvend`}
                      name="endpoint"
                      type="url"
                      value={providerEndpoint}
                      onChange={(e) => {
                        setProviderResult("");
                        setProviderEndpoint(e.target.value);
                      }}
                      autoCorrect="off"
                      autoCapitalize="none"
                      spellCheck={false}
                      required
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-prvmodel`}>{t("setup.provider.model")}</label>
                    <input
                      id={`${formId}-prvmodel`}
                      name="model"
                      type="text"
                      value={providerModel}
                      onChange={(e) => {
                        setProviderResult("");
                        setProviderModel(e.target.value);
                      }}
                      required
                    />
                  </div>
                  <div className="setup-field">
                    <label htmlFor={`${formId}-prvkey`}>{t("setup.provider.apiKey")}</label>
                    <input
                      ref={providerKeyRef}
                      id={`${formId}-prvkey`}
                      name="api_key"
                      type="password"
                      autoComplete="off"
                      onChange={() => setProviderResult("")}
                    />
                  </div>
                  <p className="setup-help">{t("setup.provider.validationNote")}</p>
                </div>
              ) : null}

              <div className="auth-actions">
                <button
                  type="submit"
                  className="secondary-btn"
                  disabled={busy}
                  data-testid="setup-provider-save"
                >
                  {providerMode === "skip"
                    ? t("setup.provider.saveSkip")
                    : t("setup.provider.saveTest")}
                </button>
                {providerResult ? (
                  <span className="setup-help" role="status">
                    {providerResult}
                  </span>
                ) : null}
              </div>
            </form>

            <div className="auth-actions setup-footer-actions">
              <button
                type="button"
                className="primary-btn"
                disabled={busy}
                onClick={() => goToStep("review")}
                data-testid="setup-next-review"
              >
                {t("setup.nextReview")}
              </button>
            </div>
          </div>
        ) : null}

        {step === "review" ? (
          <div className="setup-section" data-testid="setup-review-panel">
            <h2>{t("setup.review.summaryTitle")}</h2>
            <dl className="setup-summary">
              <dt>{t("setup.review.origin")}</dt>
              <dd className="monospace-text">
                {reviewData?.draft.public_origin ?? initialStatus.server_origin}
              </dd>
              <dt>{t("setup.review.authority")}</dt>
              <dd>{initialStatus.authority_kind ?? "local"}</dd>
              <dt>{t("setup.review.storage")}</dt>
              <dd>
                {reviewData?.draft.storage.backend ?? draft?.storage.backend ?? "sqlite"} (
                {reviewData?.draft.storage.checked
                  ? t("setup.review.checked")
                  : t("setup.review.unchecked")}
                )
              </dd>
              <dt>{t("setup.review.provider")}</dt>
              <dd>
                {reviewData?.draft.provider.mode ?? draft?.provider.mode ?? "skip"} (
                {reviewData?.draft.provider.checked
                  ? t("setup.review.checked")
                  : t("setup.review.unchecked")}
                )
              </dd>
            </dl>

            <h2>{t("setup.resources.title")}</h2>
            <p className="setup-help">{t("setup.resources.executionNote")}</p>
            <ul className="setup-resource-list">
              {resources.map((res) => (
                <li
                  key={`${res.kind}:${res.id}`}
                  className="setup-resource-item"
                  data-status={res.status}
                >
                  <div className="setup-resource-head">
                    <span className="monospace-text">
                      {res.kind} / {res.id}
                    </span>
                    <span className="setup-badge" data-status={res.status}>
                      {t(`setup.resources.status.${res.status}`)}
                    </span>
                  </div>
                  <div className="setup-help">
                    {res.required
                      ? t("setup.resources.required")
                      : t("setup.resources.optional")}
                    {" · "}
                    {t("setup.resources.revision")}:{" "}
                    <span className="monospace-text">{shortRevision(res.revision)}</span>
                    {res.cause ? ` · ${res.cause}` : ""}
                  </div>
                </li>
              ))}
            </ul>

            {blockingReasons.length > 0 ? (
              <div className="inline-notice" role="alert" data-tone="danger">
                <strong>{t("setup.resources.blockingTitle")}</strong>
                <ul>
                  {blockingReasons.map((reason) => (
                    <li key={reason}>{reason}</li>
                  ))}
                </ul>
              </div>
            ) : null}

            {warnings.length > 0 ? (
              <div className="inline-notice" role="status" data-tone="warn">
                <strong>{t("setup.resources.warningsTitle")}</strong>
                <ul>
                  {warnings.map((w) => (
                    <li key={w}>{w}</li>
                  ))}
                </ul>
              </div>
            ) : null}

            <div className="auth-actions setup-footer-actions">
              <button
                type="button"
                className="secondary-btn"
                disabled={busy}
                onClick={() => goToStep("storage_provider")}
              >
                {t("setup.back")}
              </button>
              <button
                type="button"
                className="secondary-btn"
                disabled={busy}
                onClick={refreshReview}
                data-testid="setup-recheck-resources"
              >
                {t("setup.resources.recheck")}
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={busy || !reviewData || !reviewData.can_apply}
                onClick={handleApply}
                data-testid="setup-apply-button"
              >
                {t("setup.apply.button")}
              </button>
            </div>
          </div>
        ) : null}

        {step === "apply" ? (
          <div className="setup-section" data-testid="setup-apply-panel">
            <h2>{t("setup.apply.title")}</h2>
            <p className="setup-help monospace-text">
              {t("setup.apply.operationId")}: {shortRevision(applyOpId)}
            </p>
            <p className="setup-help">
              {t("setup.apply.statusLabel")}: {applyStatus || t("setup.working")}
            </p>
            <div className="auth-actions">
              {applyStatus === "failed" ? (
                <button
                  type="button"
                  className="secondary-btn"
                  disabled={busy}
                  onClick={() => goToStep("review")}
                >
                  {t("setup.apply.backToReview")}
                </button>
              ) : null}
              <button
                type="button"
                className="secondary-btn"
                disabled={busy}
                onClick={handleCheckOperation}
                data-testid="setup-check-operation"
              >
                {t("setup.apply.checkStatus")}
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={busy}
                onClick={handleApply}
                data-testid="setup-retry-apply"
              >
                {t("setup.apply.resume")}
              </button>
            </div>
          </div>
        ) : null}
      </section>
    </main>
  );
}
