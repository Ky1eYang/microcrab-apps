import "../../styles/owner-settings.css";
import { PredicateEditor } from "./SessionPermissionsDialog/PredicateEditor";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useApp } from "../../state";
import { t } from "../../i18n";
import { registerDocumentLeave } from "../../client/document-leave";
import {
  LIMIT_FIELDS,
  PROMPT_FIELDS,
  validateSettingsOverrides,
  type SettingsSnapshot,
  type SettingsOverrides,
} from "../../client/settings";
import { ModelCombobox } from "../ModelCombobox";
import { isDecisionProtocol } from "../../client/types";
import { SearchableSelect } from "../SearchableSelect";
import { Payload } from "../Payload";
import { PromptSettings } from "./PromptSettings";
import { agentLabel } from "../shared";

type Scope =
  | { kind: "user" }
  | { kind: "project"; id: string }
  | { kind: "session"; id: string };
import {
  byteHint,
  clearFailure,
  errorText,
  failurePath,
  focusFailure,
  type ProjectSettingsSection,
  type ProjectSettingsView,
} from "./settingsHelpers";
export type { ProjectSettingsSection } from "./settingsHelpers";
export { ProvidersSettings } from "./ProvidersSettings";

function settingsSection(path: string): ProjectSettingsSection | undefined {
  const field = /^settings\.([\w]+)/.exec(path)?.[1];
  if (field === "permissions")
    return "permissions";
  if (
    field === "limits" ||
    field === "review" ||
    field === "functional_generate" ||
    field === "delegate_generate" ||
    field === "functional_decision" ||
    field === "model_selection"
  )
    return "models";
  if (
    field === "auto_compaction" ||
    field === "auto_naming" ||
    PROMPT_FIELDS.some((name) => name === field)
  )
    return "prompts";
  if (field === "agent" || field === "mode")
    return "agents";
}

/** Each scope has its own CAS record. Saving defaults never applies to live Sessions. */
export function OwnerSettings({
  scope = { kind: "user" },
  projectView,
}: {
  scope?: Scope;
  projectView?: ProjectSettingsView;
}) {
  const { state, dispatch } = useApp();
  const identity = JSON.stringify([
    state.authSession?.principal?.owner,
    scope.kind,
    "id" in scope ? scope.id : "",
  ]);
  const [snapshot, setSnapshot] = useState<SettingsSnapshot | null>(null);
  const [draft, setDraft] = useState<SettingsOverrides>({});
  const [rules, setRules] = useState("[]");
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [discard, setDiscard] = useState(false);
  const [pendingFailure, setPendingFailure] = useState<{
    path: string;
    message: string;
  } | null>(null);
  const [visitedPrompts, setVisitedPrompts] = useState(false);
  const [promptDraftVersion, setPromptDraftVersion] = useState(0);
  const generation = useRef(0);
  const busyRef = useRef(false);
  const saving = useRef(false);
  const form = useRef<HTMLElement>(null);
  const keepEditing = useRef<HTMLButtonElement>(null);
  const continuation = useRef<(() => void) | undefined>(undefined);
  const isProjectView = !!projectView;
  const section = projectView?.section;
  const projectViewRef = useRef(projectView);
  projectViewRef.current = projectView;
  const visible = (candidate: ProjectSettingsSection) =>
    !isProjectView || section === candidate;
  const dirty =
    isProjectView &&
    !!snapshot &&
    (JSON.stringify(draft) !== JSON.stringify(snapshot.overrides) ||
      (draft.permissions !== undefined &&
        rules !==
          JSON.stringify(snapshot.overrides.permissions ?? [], null, 2)));
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  const scopeParams = scope.kind === "project" ? { project_id: scope.id } : {};
  const method = scope.kind === "user" ? "settings" : `${scope.kind}.settings`;
  const request = (operation: "get" | "set", params = {}) =>
    dispatch({
      type: "SettingsRequest",
      method: `${method}.${operation}`,
      params: { ...scopeParams, ...params },
      sessionId: scope.kind === "session" ? scope.id : undefined,
    });
  const install = (next: SettingsSnapshot) => {
    if (isProjectView) setPromptDraftVersion((version) => version + 1);
    setSnapshot(next);
    setDraft(structuredClone(next.overrides));
    setRules(JSON.stringify(next.overrides.permissions ?? [], null, 2));
  };
  const load = async () => {
    if (busyRef.current) return;
    const ticket = ++generation.current;
    busyRef.current = true;
    setBusy(true);
    setError("");
    try {
      const next = await request("get");
      if (ticket === generation.current) install(next);
    } catch (failure) {
      if (ticket === generation.current) setError(errorText(failure));
    } finally {
      if (ticket === generation.current) {
        busyRef.current = false;
        setBusy(false);
      }
    }
  };
  useLayoutEffect(() => {
    busyRef.current = false;
    saving.current = false;
    setSnapshot(null);
    setDraft({});
    setStatus("");
    void load();
    return () => {
      generation.current++;
    };
  }, [identity]);
  useEffect(() => {
    if (!isProjectView) return;
    const unregister = registerDocumentLeave(
      () => form.current,
      (proceed) => {
        if (saving.current || (busyRef.current && dirtyRef.current)) return false;
        if (!dirtyRef.current) return true;
        continuation.current = proceed;
        setDiscard(true);
        return false;
      },
    );
    const beforeUnload = (event: BeforeUnloadEvent) => {
      if (dirtyRef.current || saving.current) event.preventDefault();
    };
    window.addEventListener("beforeunload", beforeUnload);
    return () => {
      unregister();
      window.removeEventListener("beforeunload", beforeUnload);
    };
  }, [isProjectView]);
  useLayoutEffect(() => {
    if (!discard) return;
    const opener = document.activeElement;
    keepEditing.current?.focus();
    keepEditing.current?.scrollIntoView({ block: "nearest" });
    return () => {
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  }, [discard]);
  useEffect(() => {
    if (section === "prompts") setVisitedPrompts(true);
  }, [section]);
  useEffect(() => {
    if (!pendingFailure) return;
    focusFailure(form.current, pendingFailure.path, pendingFailure.message);
    setPendingFailure(null);
  }, [pendingFailure]);
  const change = (key: keyof SettingsOverrides, value: unknown) => {
    setStatus("");
    setDraft((current) => {
      const next = { ...current };
      if (value === undefined) delete next[key];
      else (next as Record<string, unknown>)[key] = value;
      return next;
    });
  };
  const save = async () => {
    if (!snapshot || busyRef.current) return;
    const ticket = generation.current;
    try {
      const next = { ...draft };
      for (const field of PROMPT_FIELDS)
        if (scope.kind === "session" || next[field] == null) delete next[field];
      if (draft.permissions !== undefined) {
        try {
          next.permissions = JSON.parse(rules);
        } catch {
          throw Error(t("settingsUX.rulesJson"));
        }
      }
      for (const field of LIMIT_FIELDS) {
        const value = next.limits?.[field];
        if (value !== undefined && value > snapshot.constraints.limits[field])
          throw Error(
            `settings.limits.${field}: ${t("settingsUX.maximum", { value: snapshot.constraints.limits[field] })}`,
          );
      }
      validateSettingsOverrides(next);
      saving.current = true;
      busyRef.current = true;
      setBusy(true);
      setError("");
      const saved = await request("set", {
        expected_revision: snapshot.revision,
        overrides: next,
        operation_id: crypto.randomUUID(),
      });
      if (ticket === generation.current) {
        install(saved);
        setStatus(
          t(
            scope.kind === "session"
              ? `ownerSettings.application.${saved.application}`
              : "ownerSettings.saved",
          ) + (saved.reason ? ` · ${saved.reason}` : ""),
        );
      }
    } catch (failure) {
      if (ticket === generation.current) {
        setError(errorText(failure));
        const path =
          errorText(failure) === t("settingsUX.rulesJson")
            ? "settings.permissions"
            : failurePath(failure);
        const view = projectViewRef.current;
        if (!view) focusFailure(form.current, path, errorText(failure));
        else if (view.section) {
          // A save is for the whole Project draft, not just the current tab.
          const target = settingsSection(path);
          if (target) view.onSectionChange(target);
          setPendingFailure({ path, message: errorText(failure) });
        }
      }
    } finally {
      if (ticket === generation.current) {
        saving.current = false;
        busyRef.current = false;
        setBusy(false);
      }
    }
  };
  const generateModels = state.availableModels
    .filter((model) => !isDecisionProtocol(model.protocol))
    .flatMap((model) =>
      [null, ...model.variants].map((variant) => ({
        label: `${model.name} · ${model.providerId}${variant ? ` · ${variant}` : ""}`,
        value: {
          provider_id: model.providerId,
          model: model.id,
          ...(variant ? { variant } : {}),
        },
      })),
    );
  const decisionModels = state.availableModels.flatMap((model) =>
    isDecisionProtocol(model.protocol)
      ? [
          {
            label: `${model.name} · ${model.providerId} [${t("ownerSettings.decisionNativeBadge", { protocol: model.protocol ?? "decision" })}]`,
            value: {
              provider_id: model.providerId,
              model: model.id,
            },
          },
        ]
      : [null, ...model.variants].map((variant) => ({
          label: `${model.name} · ${model.providerId}${variant ? ` · ${variant}` : ""}`,
          value: {
            provider_id: model.providerId,
            model: model.id,
            ...(variant ? { variant } : {}),
          },
        })),
  );
  const agents =
    !projectView ||
    (scope.kind === "project" &&
      state.hostConnection?.projectId === scope.id &&
      state.hostConnection.state === "ready")
      ? state.agents
      : [];
  const modelSelect = (field: "model_selection" | "functional_generate" | "delegate_generate" | "functional_decision") => (
    <ModelCombobox
      label={t(`ownerSettings.${field}`)}
      models={field === "functional_decision" ? decisionModels : generateModels}
      value={draft[field]}
      allowCurrent={field !== "model_selection"}
      nullLabel={
        field === "functional_decision"
          ? t("ownerSettings.inheritFunctionalModel")
          : t("ownerSettings.currentModel")
      }
      validationPath={`settings.${field}`}
      disabled={busy}
      recentScope={
        state.authSession?.principal?.owner
          ? JSON.stringify([state.apiBase, state.authSession.principal.owner])
          : undefined
      }
      onChange={(value) => change(field, value)}
    />
  );
  const booleanSelect = (field: "review" | "auto_naming") => (
    <select
      className="settings-input"
      aria-label={t(`ownerSettings.${field}`)}
      disabled={busy}
      value={draft[field] === undefined ? "" : String(draft[field])}
      onChange={(e) =>
        change(
          field,
          e.target.value === "" ? undefined : e.target.value === "true",
        )
      }
    >
      <option value="">{t("ownerSettings.inherit")}</option>
      <option value="true">{t("ownerSettings.enabled")}</option>
      <option value="false">{t("ownerSettings.disabled")}</option>
    </select>
  );
  const source = (field: string) => {
    const effectiveValue = (
      snapshot?.effective as unknown as Record<string, unknown>
    )?.[field];
    const desiredValue = (
      snapshot?.desired_effective as unknown as Record<string, unknown>
    )?.[field];
    const inheritedDiffers =
      scope.kind === "session" &&
      snapshot != null &&
      JSON.stringify(desiredValue) !== JSON.stringify(effectiveValue);
    return (
      <span className="settings-row-sub">
        {t("ownerSettings.effective", {
          value: JSON.stringify(effectiveValue) ?? "—",
          source: t(
            `ownerSettings.source.${snapshot?.sources[field] ?? "admin"}`,
          ),
        })}
        {inheritedDiffers && (
          <>
            {" · "}
            {t("ownerSettings.desired", {
              value: JSON.stringify(desiredValue) ?? "—",
            })}
          </>
        )}
      </span>
    );
  };
  const reviewControls = (
    <label className="settings-form-group">
      <span className="settings-form-label">{t("ownerSettings.review")}</span>
      {booleanSelect("review")}
      {source("review")}
    </label>
  );
  return (
    <section
      ref={form}
      onChangeCapture={() => clearFailure(form.current)}
      className="settings-ergonomics"
      data-testid={`owner-settings-${scope.kind}`}
      data-inactive-project-settings={
        isProjectView && !section ? "true" : undefined
      }
      hidden={isProjectView && !section && !discard}
      aria-busy={busy}
    >
      <p className="settings-description">
        {t(
          scope.kind === "session"
            ? "ownerSettings.liveHint"
            : "ownerSettings.defaultsHint",
        )}
      </p>
      <p className="settings-description">{t("ownerSettings.precedence")}</p>
      {isProjectView && (
        <p className="settings-description">
          {t("project.settings.sharedSave")}
        </p>
      )}
      {error && (
        <p role="alert" className="inline-notice" data-tone="danger">
          {error}
        </p>
      )}
      {status && (
        <p role="status" className="inline-notice">
          {status}
        </p>
      )}
      {snapshot && (
        <>
          {visible("models") && (
            <section
              className="settings-section-card settings-model-default"
              data-testid="settings-model-default"
            >
              <div className="settings-section-head">
                <h4 className="settings-section-title">
                  {t(
                    scope.kind === "session"
                      ? "ownerSettings.model_selection"
                      : "settingsUX.newSessionModel",
                  )}
                </h4>
                <div className="settings-section-meta">
                  <span
                    className="limit-source-pill"
                    data-testid="settings-revisions"
                  >
                    {t("ownerSettings.revisions", {
                      desired: snapshot.revision,
                      applied: snapshot.applied_revision ?? snapshot.revision,
                    })}
                  </span>
                </div>
              </div>
              <p className="settings-description">
                {t(
                  scope.kind === "session"
                    ? "ownerSettings.liveHint"
                    : "settingsUX.newSessionHint",
                )}
              </p>
              {modelSelect("model_selection")}
              {source("model_selection")}
              <div className="settings-form-group">
                <span className="settings-form-label">
                  {t("ownerSettings.functional_generate")}
                </span>
                {modelSelect("functional_generate")}
                {source("functional_generate")}
              </div>
              <div className="settings-form-group">
                <span className="settings-form-label">
                  {t("ownerSettings.delegate_generate")}
                </span>
                {modelSelect("delegate_generate")}
                {source("delegate_generate")}
              </div>
              <div className="settings-form-group">
                <span className="settings-form-label">
                  {t("ownerSettings.functional_decision")}
                </span>
                {modelSelect("functional_decision")}
                {source("functional_decision")}
                {(() => {
                  const fmt = (sel?: { provider_id: string; model: string; variant?: string | null } | null) =>
                    sel ? `${sel.provider_id}/${sel.model}${sel.variant ? `@${sel.variant}` : ""}` : "—";
                  const describe = (cfg?: {
                    functional_decision?: { provider_id: string; model: string; variant?: string | null } | null;
                    functional_generate?: { provider_id: string; model: string; variant?: string | null } | null;
                    model_selection?: { provider_id: string; model: string; variant?: string | null } | null;
                  } | null) => {
                    const explicit = cfg?.functional_decision;
                    const gen = cfg?.functional_generate;
                    const main = cfg?.model_selection;
                    if (explicit) {
                      const catalogMatch = state.availableModels.find(
                        (m) => m.providerId === explicit.provider_id && m.id === explicit.model,
                      );
                      if (!catalogMatch) {
                        return t("ownerSettings.decisionRoute.configured", {
                          target: fmt(explicit),
                        });
                      }
                      if (isDecisionProtocol(catalogMatch.protocol)) {
                        return t("ownerSettings.decisionRoute.native", {
                          protocol: catalogMatch.protocol ?? "decision",
                          target: fmt(explicit),
                        });
                      }
                      return t("ownerSettings.decisionRoute.converted", { target: fmt(explicit) });
                    }
                    if (gen) {
                      return t("ownerSettings.decisionRoute.inheritGenerate", { target: fmt(gen) });
                    }
                    return t("ownerSettings.decisionRoute.inheritMain", { target: fmt(main) });
                  };
                  const activeRoute = describe(snapshot?.effective);
                  const desiredRoute =
                    scope.kind === "session" && snapshot?.desired_effective
                      ? describe(snapshot.desired_effective)
                      : null;
                  const desiredDiffers =
                    desiredRoute != null && desiredRoute !== activeRoute;
                  return (
                    <span className="settings-row-sub" data-testid="functional-decision-route">
                      {activeRoute}
                      {desiredDiffers && (
                        <>
                          {" · "}
                          {t("ownerSettings.desired", { value: desiredRoute })}
                        </>
                      )}
                    </span>
                  );
                })()}
              </div>
              <p className="inline-notice" data-testid="settings-application">
                {t(`ownerSettings.application.${snapshot.application}`)}
                {snapshot.reason && ` · ${snapshot.reason}`}
              </p>
              {snapshot.applied_revision !== snapshot.revision && (
                <Payload
                  value={snapshot.desired_effective}
                  testid="settings-desired-effective"
                />
              )}
              {projectView && (
                <div className="settings-form-grid">
                  {reviewControls}
                </div>
              )}
            </section>
          )}

          {visible("agents") && (
            <section className="settings-section-card">
              <div className="settings-section-head">
                <h4 className="settings-section-title">
                  {t("ownerSettings.agentMode")}
                </h4>
              </div>
              <div className="settings-form-grid">
                <div className="settings-form-group">
                  <span className="settings-form-label">
                    {t("ownerSettings.agent")}
                  </span>
                  <SearchableSelect<string | undefined>
                    label={t("ownerSettings.agent")}
                    disabled={busy}
                    valueKey={draft.agent ?? ""}
                    options={[
                      {
                        key: "",
                        label: t("ownerSettings.inherit"),
                        value: undefined,
                      },
                      ...agents.map((agent) => ({
                        key: agent.name,
                        label: agentLabel(agent.name),
                        value: agent.name,
                      })),
                    ]}
                    onChange={(value) => {
                      change("agent", value);
                      change("mode", undefined);
                    }}
                  />
                  {source("agent")}
                </div>
                <div className="settings-form-group">
                  <span className="settings-form-label">
                    {t("ownerSettings.mode")}
                  </span>
                  <SearchableSelect<string | undefined>
                    label={t("ownerSettings.mode")}
                    disabled={busy}
                    valueKey={draft.mode ?? ""}
                    options={[
                      {
                        key: "",
                        label: t("ownerSettings.inherit"),
                        value: undefined,
                      },
                      ...(agents
                        .find(
                          (agent) =>
                            agent.name ===
                            (draft.agent ?? snapshot.effective.agent),
                        )
                        ?.modes.map((mode) => ({
                          key: mode.name,
                          label: mode.description
                            ? `${mode.name} · ${mode.description}`
                            : mode.name,
                          value: mode.name,
                        })) ?? []),
                    ]}
                    onChange={(value) => change("mode", value)}
                  />
                  {source("mode")}
                </div>
              </div>
              {scope.kind === "session" &&
                state.publicState?.mode_prompt !== undefined && (
                  <div className="settings-subpanel">
                    <div className="settings-section-title">
                      {t("ownerSettings.modeState")}
                    </div>
                    <p className="settings-description">
                      {t("ownerSettings.modeBoundary")}
                    </p>
                    <Payload
                      value={{
                        mode: state.publicState.mode,
                        mode_prompt: state.publicState.mode_prompt,
                      }}
                      testid="settings-mode-state"
                    />
                  </div>
                )}
            </section>
          )}

          {(visible("prompts") || visitedPrompts) && (
            <div hidden={!visible("prompts")}>
              <PromptSettings
                key={promptDraftVersion}
                draft={draft}
                snapshot={snapshot}
                busy={busy}
                frozen={scope.kind === "session"}
                onChange={change}
              />
            </div>
          )}

          {visible("models") && (
            <section className="settings-section-card">
              <div className="settings-section-head">
                <h4 className="settings-section-title">
                  {t("ownerSettings.limits")}
                </h4>
              </div>
              <div className="limits-groups-stack">
                {(
                  [
                    {
                      key: "timeouts",
                      fields: [
                        "interaction_timeout_ms",
                        "lifecycle_timeout_ms",
                        "sleep_max_ms",
                      ],
                    },
                    {
                      key: "bytes",
                      fields: ["output_buffer_bytes", "max_output_tokens"],
                    },
                    {
                      key: "processes",
                      fields: [
                        "max_processes",
                        "max_retained_processes",
                        "max_pending_executions",
                        "max_retained_executions",
                        "max_execution_buffers",
                      ],
                    },
                    {
                      key: "rounds",
                      fields: ["max_rounds", "max_consecutive_agent_wakes"],
                    },
                  ] as const
                ).map((group) => (
                  <div className="limits-group-card" key={group.key}>
                    <h5 className="limits-group-title">
                      {t(`ownerSettings.limitGroup.${group.key}`)}
                    </h5>
                    <div className="limits-grid">
                      {group.fields.map((field) => {
                        const unit = field.endsWith("_ms")
                          ? "ms"
                          : field.endsWith("_bytes")
                            ? "bytes"
                            : field.endsWith("_tokens")
                              ? "tokens"
                              : "";
                        const effectiveVal = snapshot.effective.limits[field];
                        const sourceKey =
                          snapshot.sources[`limits.${field}`] ?? "admin";
                        return (
                          <label className="limit-tile" key={field}>
                            <div className="limit-tile-top">
                              <span className="limit-tile-label">
                                {t(`ownerSettings.limit.${field}`)}
                              </span>
                              <span className="limit-source-pill">
                                {draft.limits?.[field] === undefined
                                  ? t("ownerSettings.inherit")
                                  : t(`ownerSettings.source.${scope.kind}`)}
                              </span>
                            </div>
                            <div className="limit-input-wrap">
                              <input
                                className="settings-input"
                                disabled={busy}
                                data-testid={`limit-${field}`}
                                data-validation-path={`settings.limits.${field}`}
                                type="number"
                                min={
                                  field === "max_retained_processes" ||
                                  field === "max_consecutive_agent_wakes"
                                    ? 0
                                    : 1
                                }
                                step="1"
                                max={snapshot.constraints.limits[field]}
                                placeholder={String(
                                  snapshot.effective.limits[field],
                                )}
                                value={draft.limits?.[field] ?? ""}
                                onChange={(e) => {
                                  const limits = { ...draft.limits };
                                  if (e.target.value === "")
                                    delete limits[field];
                                  else limits[field] = Number(e.target.value);
                                  change(
                                    "limits",
                                    Object.keys(limits).length
                                      ? limits
                                      : undefined,
                                  );
                                }}
                              />
                              {unit && (
                                <span className="limit-unit">{unit}</span>
                              )}
                            </div>
                            <div className="limit-tile-meta">
                              <span>
                                {t("ownerSettings.effective", {
                                  value: field.endsWith("_bytes")
                                    ? `${effectiveVal} · ${byteHint(effectiveVal)}`
                                    : effectiveVal,
                                  source: t(
                                    `ownerSettings.source.${sourceKey}`,
                                  ),
                                })}
                                {field.endsWith("_bytes") &&
                                  draft.limits?.[field] !== undefined &&
                                  draft.limits[field] !== effectiveVal && (
                                    <span className="limit-draft-hint">
                                      {t("ownerSettings.draftValue", {
                                        value: byteHint(draft.limits[field]),
                                      })}
                                    </span>
                                  )}
                              </span>
                              <span>
                                {t("ownerSettings.limitMax", {
                                  maximum: snapshot.constraints.limits[field],
                                })}
                              </span>
                            </div>
                          </label>
                        );
                      })}
                    </div>
                  </div>
                ))}
              </div>
            </section>
          )}

          {visible("permissions") && (
            <section className="settings-section-card">
              <div className="settings-section-head">
                <h4 className="settings-section-title">
                  {t("ownerSettings.permissions")}
                </h4>
              </div>
              <div className="settings-form-grid">
                {!projectView && reviewControls}
              </div>
              <label className="settings-toggle-row">
                <span>{t("ownerSettings.overridePermissions")}</span>
                <input
                  type="checkbox"
                  disabled={busy}
                  checked={draft.permissions !== undefined}
                  onChange={(e) =>
                    change("permissions", e.target.checked ? [] : undefined)
                  }
                />
              </label>
              {draft.permissions !== undefined && (
                <div className="settings-subpanel">
                  <PredicateEditor
                    rules={draft.permissions}
                    disabled={busy}
                    onChange={(permissions) => {
                      change("permissions", permissions);
                      setRules(JSON.stringify(permissions, null, 2));
                    }}
                  />
                  <label className="settings-form-group">
                    <span className="settings-form-label">
                      {t("ownerSettings.permissionRules")}
                    </span>
                    <textarea
                      className="settings-input monospace-text"
                      rows={8}
                      disabled={busy}
                      value={rules}
                      onChange={(e) => setRules(e.target.value)}
                      data-testid="settings-permission-rules"
                      data-validation-path="settings.permissions"
                    />
                  </label>
                </div>
              )}
            </section>
          )}

          {visible("prompts") && (
            <section className="settings-section-card">
              <div className="settings-section-head">
                <h4 className="settings-section-title">
                  {t("ownerSettings.behavior")}
                </h4>
              </div>
              <label className="settings-form-group">
                <span className="settings-form-label">
                  {t("ownerSettings.auto_naming")}
                </span>
                {booleanSelect("auto_naming")}
                {source("auto_naming")}
              </label>
              <label className="settings-toggle-row">
                <span>{t("ownerSettings.overrideCompaction")}</span>
                <input
                  type="checkbox"
                  disabled={busy}
                  checked={draft.auto_compaction !== undefined}
                  onChange={(e) =>
                    change(
                      "auto_compaction",
                      e.target.checked
                        ? (snapshot.effective.auto_compaction ?? {
                            enabled: true,
                            turn_threshold: 0.8,
                            round_threshold: 0.95,
                            headroom_tokens: 0,
                          })
                        : undefined,
                    )
                  }
                />
              </label>
              {draft.auto_compaction && (
                <div className="settings-subpanel">
                  <label className="settings-toggle-row">
                    <span>{t("ownerSettings.enabled")}</span>
                    <input
                      type="checkbox"
                      disabled={busy}
                      checked={draft.auto_compaction.enabled}
                      onChange={(e) =>
                        change("auto_compaction", {
                          ...draft.auto_compaction,
                          enabled: e.target.checked,
                        })
                      }
                    />
                  </label>
                  <div className="settings-form-grid-3">
                    {(
                      [
                        "turn_threshold",
                        "round_threshold",
                        "headroom_tokens",
                      ] as const
                    ).map((field) => (
                      <label className="settings-form-group" key={field}>
                        <span className="settings-form-label">
                          {t(`ownerSettings.${field}`)}
                        </span>
                        <input
                          className="settings-input"
                          type="number"
                          disabled={busy}
                          step={field === "headroom_tokens" ? 1 : 0.01}
                          data-validation-path={`settings.auto_compaction.${field}`}
                          value={draft.auto_compaction![field]}
                          onChange={(e) =>
                            change("auto_compaction", {
                              ...draft.auto_compaction,
                              [field]: Number(e.target.value),
                            })
                          }
                        />
                      </label>
                    ))}
                  </div>
                </div>
              )}
              {source("auto_compaction")}
            </section>
          )}
        </>
      )}
      <div className="settings-actions-row settings-sticky-actions">
        <button
          className="primary-btn"
          disabled={!snapshot || busy}
          onClick={() => void save()}
          data-testid="settings-save"
        >
          {t(
            scope.kind === "session"
              ? "ownerSettings.apply"
              : "ownerSettings.save",
          )}
        </button>
        <button
          className="ghost-btn"
          disabled={busy}
          onClick={() => void load()}
        >
          {t("ownerSettings.reload")}
        </button>
        <button
          className="ghost-btn"
          disabled={!snapshot || busy}
          onClick={() => {
            if (isProjectView) setPromptDraftVersion((version) => version + 1);
            setDraft({});
            setRules("[]");
            setStatus("");
          }}
        >
          {t("ownerSettings.reset")}
        </button>
      </div>
      {discard && (
        <div role="alertdialog" aria-label={t("project.settings.draftTitle")}>
          <p>{t("project.settings.draftHint")}</p>
          <div className="settings-actions-row">
            <button
              type="button"
              ref={keepEditing}
              className="ghost-btn"
              onClick={() => {
                continuation.current = undefined;
                setDiscard(false);
              }}
            >
              {t("project.settings.keepEditing")}
            </button>
            <button
              type="button"
              className="ghost-btn"
              onClick={() => {
                if (busyRef.current || !snapshot) return;
                const proceed = continuation.current;
                continuation.current = undefined;
                dirtyRef.current = false;
                install(snapshot);
                setDiscard(false);
                proceed?.();
              }}
            >
              {t("project.settings.discardLeave")}
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
