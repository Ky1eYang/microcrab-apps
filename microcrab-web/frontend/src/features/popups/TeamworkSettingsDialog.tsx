import "../../styles/teamwork.css";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import type { TeamworkMemberInput, TeamworkView } from "../../client/teamworks";
import { t } from "../../i18n";
import { useApp } from "../../state";
import { NativeDialog } from "../../ui/Dialog";
import { Icon, agentLabel } from "../shared";
import { OwnerSettings } from "./OwnerSettings";

type TeamworkTab = "general" | "members" | "agent";
const TABS: readonly TeamworkTab[] = ["general", "members", "agent"];
const MEMBER_ALIAS_PATTERN = /^[a-zA-Z][a-zA-Z0-9_-]{0,63}$/;

function sortOrchestratorFirst<T extends { agent?: string | null; title?: string; id: string }>(
  rows: T[],
): T[] {
  return [...rows].sort((a, b) => {
    const aOrch = a.agent === "orchestrator" ? 0 : 1;
    const bOrch = b.agent === "orchestrator" ? 0 : 1;
    if (aOrch !== bOrch) return aOrch - bOrch;
    return (a.title || a.id).localeCompare(b.title || b.id);
  });
}

function coordinatorOptionValue(agent: {
  name: string;
  component?: string;
}): string {
  return agent.component ? `${agent.component}::${agent.name}` : agent.name;
}

function parseCoordinatorOption(raw: string): {
  agent?: string;
  component?: string;
} {
  const trimmed = raw.trim();
  if (!trimmed) return {};
  const sep = trimmed.indexOf("::");
  if (sep > 0) {
    const component = trimmed.slice(0, sep).trim();
    const agent = trimmed.slice(sep + 2).trim();
    return {
      component: component || undefined,
      agent: agent || undefined,
    };
  }
  return { agent: trimmed };
}

export function TeamworkSettingsDialog() {
  const { state } = useApp();
  const popup = state.popup;
  if (popup.type !== "teamworkSettings") return null;

  const teamwork = popup.teamworkId
    ? state.teamworks.find((item) => item.id === popup.teamworkId) ?? null
    : null;
  const key = `${popup.teamworkId ?? "new"}:${teamwork?.revision ?? 0}`;

  return (
    <TeamworkSettingsContent
      key={key}
      teamwork={teamwork}
      initialTab={popup.tab}
    />
  );
}

function TeamworkSettingsContent({
  teamwork,
  initialTab,
}: {
  teamwork: TeamworkView | null;
  initialTab: TeamworkTab;
}) {
  const { state, dispatch } = useApp();
  const titleId = useId();
  const tabsRef = useRef<HTMLDivElement>(null);
  const [tab, setTab] = useState<TeamworkTab>(initialTab);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const nonProvisionalProjects = useMemo(
    () => state.projects.filter((project) => !project.provisional),
    [state.projects],
  );
  const firstHostProject =
    teamwork?.host_project_id ??
    state.draftWorkspace.projectId ??
    nonProvisionalProjects[0]?.id ??
    state.projects[0]?.id ??
    "";

  const mainAgents = useMemo(
    () =>
      state.agents.filter((a) =>
        a.modes.some(
          (m) =>
            m.role === "main_agent" || m.role === "both" || m.role === undefined,
        ),
      ),
    [state.agents],
  );

  // General & Create state
  const [name, setName] = useState(teamwork?.name ?? "");
  const [description, setDescription] = useState(teamwork?.description ?? "");
  const [hostProjectId, setHostProjectId] = useState(firstHostProject);
  const [coordinatorSelection, setCoordinatorSelection] = useState(() => {
    const preferred =
      mainAgents.find((a) => a.name === "orchestrator") ??
      (state.draftAgent
        ? mainAgents.find((a) => a.name === state.draftAgent)
        : undefined);
    return preferred ? coordinatorOptionValue(preferred) : "";
  });
  const [coordinatorMode, setCoordinatorMode] = useState("");
  const [deleteSessionToo, setDeleteSessionToo] = useState(false);

  // Members state
  const [draftMembers, setDraftMembers] = useState<TeamworkMemberInput[]>(() =>
    (teamwork?.members ?? []).map((member) => ({
      alias: member.alias,
      project_id: member.project_id,
      session_id: member.session_id,
      role_summary: member.role_summary,
      enabled: member.enabled,
    })),
  );
  const defaultPickerProjectId = useMemo(() => {
    if (
      teamwork?.host_project_id &&
      state.projects.some((p) => p.id === teamwork.host_project_id)
    ) {
      return teamwork.host_project_id;
    }
    return nonProvisionalProjects[0]?.id ?? state.projects[0]?.id ?? "";
  }, [teamwork?.host_project_id, nonProvisionalProjects, state.projects]);
  const [pickerProjectId, setPickerProjectId] = useState(
    () => defaultPickerProjectId,
  );
  const [pickerSessionId, setPickerSessionId] = useState("");
  const [pickerAlias, setPickerAlias] = useState("");
  const [pickerRoleSummary, setPickerRoleSummary] = useState("");
  const [showAddMember, setShowAddMember] = useState(false);
  const [refreshingTargets, setRefreshingTargets] = useState(false);
  const refreshSeqRef = useRef(0);

  const refreshTargetLists = useCallback(async () => {
    const seq = ++refreshSeqRef.current;
    setRefreshingTargets(true);
    try {
      await Promise.allSettled([
        dispatch({ type: "RefreshProjects" }),
        dispatch({ type: "RefreshSessions" }),
      ]);
    } finally {
      if (refreshSeqRef.current === seq) {
        setRefreshingTargets(false);
      }
    }
  }, [dispatch]);

  useEffect(() => {
    setTab(initialTab);
    setShowAddMember(false);
  }, [initialTab, teamwork?.id]);

  useEffect(() => {
    if (tab === "members") {
      void refreshTargetLists();
    }
  }, [tab, teamwork?.id, refreshTargetLists]);

  useEffect(() => {
    if (!hostProjectId && firstHostProject) {
      setHostProjectId(firstHostProject);
    }
  }, [hostProjectId, firstHostProject]);

  useEffect(() => {
    if (!pickerProjectId || !state.projects.some((p) => p.id === pickerProjectId)) {
      if (defaultPickerProjectId && defaultPickerProjectId !== pickerProjectId) {
        setPickerProjectId(defaultPickerProjectId);
      }
    }
  }, [pickerProjectId, state.projects, defaultPickerProjectId]);

  const dismiss = () => {
    if (!busy) void dispatch({ type: "DismissPopup" });
  };

  const candidateSessions = useMemo(() => {
    const raw = state.sessions.filter(
      (s) =>
        !s.parentID &&
        s.projectID === pickerProjectId &&
        s.id !== teamwork?.teamwork_session_id,
    );
    return sortOrchestratorFirst(raw);
  }, [state.sessions, pickerProjectId, teamwork?.teamwork_session_id]);

  useEffect(() => {
    if (!candidateSessions.some((s) => s.id === pickerSessionId)) {
      setPickerSessionId(candidateSessions[0]?.id ?? "");
    }
  }, [candidateSessions, pickerSessionId]);

  const pickerProjectNeedsExternalSpeaker = useMemo(() => {
    if (!pickerProjectId) return false;
    const known = teamwork?.members.find((m) => m.project_id === pickerProjectId);
    return known?.external_messaging_enabled !== true;
  }, [pickerProjectId, teamwork?.members]);

  const projectNeedingOptIn = useMemo(() => {
    if (!teamwork) return [] as string[];
    const knownExisting = new Map<string, boolean>();
    for (const member of teamwork.members) {
      knownExisting.set(member.project_id, member.external_messaging_enabled);
    }
    const pendingProjects = new Set<string>();
    for (const member of draftMembers) {
      if (knownExisting.get(member.project_id) !== true) {
        pendingProjects.add(member.project_id);
      }
    }
    return [...pendingProjects];
  }, [teamwork, draftMembers]);

  const switchTab = (next: TeamworkTab) => {
    setTab(next);
    void dispatch({ type: "SetTeamworkSettingsTab", value: next });
  };

  const handleTabKeyDown = (event: ReactKeyboardEvent, index: number) => {
    let next = index;
    if (event.key === "Home") next = 0;
    else if (event.key === "End") next = TABS.length - 1;
    else if (event.key === "ArrowRight") next++;
    else if (event.key === "ArrowLeft") next--;
    else return;
    event.preventDefault();
    const targetTab = TABS[(next + TABS.length) % TABS.length];
    tabsRef.current
      ?.querySelector<HTMLButtonElement>(`[data-teamwork-tab="${targetTab}"]`)
      ?.focus();
  };

  const handleSaveGeneral = async () => {
    if (!name.trim()) {
      setError(t("teamwork.error.nameRequired"));
      return;
    }
    if (!hostProjectId) {
      setError(t("teamwork.error.hostRequired"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      if (!teamwork) {
        const picked = parseCoordinatorOption(coordinatorSelection);
        await dispatch({
          type: "CreateTeamwork",
          payload: {
            name: name.trim(),
            description: description.trim(),
            host_project_id: hostProjectId,
            component: picked.component,
            agent: picked.agent,
            mode: coordinatorMode.trim() || undefined,
          },
          attachAfter: true,
        });
      } else {
        await dispatch({
          type: "UpdateTeamwork",
          teamworkId: teamwork.id,
          payload: {
            expected_revision: teamwork.revision,
            name: name.trim(),
            description: description.trim(),
            host_project_id: hostProjectId,
          },
        });
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleAddMember = () => {
    const cleanAlias = pickerAlias.trim();
    if (!cleanAlias || !pickerProjectId || !pickerSessionId) {
      setError(t("teamwork.error.memberFieldsRequired"));
      return;
    }
    if (!MEMBER_ALIAS_PATTERN.test(cleanAlias)) {
      setError(t("teamwork.error.invalidAlias"));
      return;
    }
    if (draftMembers.some((m) => m.alias === cleanAlias)) {
      setError(t("teamwork.error.duplicateAlias"));
      return;
    }
    if (draftMembers.some((m) => m.session_id === pickerSessionId)) {
      setError(t("teamwork.error.duplicateSession"));
      return;
    }
    setError(null);
    setDraftMembers((prev) => [
      ...prev,
      {
        alias: cleanAlias,
        project_id: pickerProjectId,
        session_id: pickerSessionId,
        role_summary: pickerRoleSummary.trim(),
        enabled: true,
      },
    ]);
    setPickerAlias("");
    setPickerRoleSummary("");
    setShowAddMember(false);
  };

  const handleSaveMembers = async () => {
    if (!teamwork) return;
    setBusy(true);
    setError(null);
    try {
      await dispatch({
        type: "ReplaceTeamworkMembers",
        teamworkId: teamwork.id,
        payload: {
          expected_revision: teamwork.revision,
          members: draftMembers,
          enable_project_external_messaging: projectNeedingOptIn,
        },
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleDelete = async () => {
    if (!teamwork) return;
    setBusy(true);
    setError(null);
    try {
      await dispatch({
        type: "DeleteTeamwork",
        teamworkId: teamwork.id,
        deleteSession: deleteSessionToo,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <NativeDialog
      open
      onClose={dismiss}
      labelledBy={titleId}
      className="sb-native-dialog teamwork-settings-dialog"
    >
      <div className="teamwork-dialog-box" data-testid="teamwork-settings-dialog">
        <header className="teamwork-dialog-header">
          <div className="teamwork-dialog-title-wrap">
            <h2 id={titleId} className="teamwork-dialog-title">
              {teamwork
                ? t("teamwork.dialog.editTitle", { name: teamwork.name })
                : t("teamwork.dialog.createTitle")}
            </h2>
            {teamwork && (
              <span className="teamwork-rev-badge">rev {teamwork.revision}</span>
            )}
          </div>
          <button
            type="button"
            className="settings-close-btn"
            aria-label={t("popup.close")}
            disabled={busy}
            onClick={dismiss}
          >
            <Icon name="close" size={16} />
          </button>
        </header>

        <div
          ref={tabsRef}
          className="teamwork-tablist"
          role="tablist"
          aria-label={t("teamwork.dialog.tabsLabel")}
        >
          {TABS.map((item, idx) => (
            <button
              key={item}
              type="button"
              id={`tw-tab-${item}`}
              role="tab"
              data-teamwork-tab={item}
              data-testid={`teamwork-tab-${item}`}
              aria-selected={tab === item}
              tabIndex={tab === item ? 0 : -1}
              className="teamwork-tab-btn"
              onClick={() => switchTab(item)}
              onKeyDown={(event) => handleTabKeyDown(event, idx)}
            >
              <span>{t(`teamwork.tab.${item}`)}</span>
            </button>
          ))}
        </div>

        <div className="teamwork-dialog-body">
          {error && (
            <div className="teamwork-error-banner" role="alert">
              {error}
            </div>
          )}

          {/* Tab 1: General & Host */}
          <div
            id="tw-panel-general"
            role="tabpanel"
            aria-labelledby="tw-tab-general"
            className="teamwork-tabpanel"
            hidden={tab !== "general"}
          >
            <div className="teamwork-stack">
              <div className="teamwork-field">
                <label className="teamwork-field-label" htmlFor="tw-name-input">
                  {t("teamwork.field.name")}
                </label>
                <input
                  id="tw-name-input"
                  className="teamwork-input"
                  value={name}
                  placeholder={t("teamwork.field.namePlaceholder")}
                  onChange={(e) => setName(e.target.value)}
                />
              </div>

              <div className="teamwork-field">
                <label className="teamwork-field-label" htmlFor="tw-desc-input">
                  {t("teamwork.field.description")}
                </label>
                <textarea
                  id="tw-desc-input"
                  className="teamwork-textarea"
                  value={description}
                  placeholder={t("teamwork.field.descriptionPlaceholder")}
                  onChange={(e) => setDescription(e.target.value)}
                />
              </div>

              <div className="teamwork-field">
                <label className="teamwork-field-label" htmlFor="tw-host-select">
                  {t("teamwork.field.hostProject")}
                </label>
                <select
                  id="tw-host-select"
                  className="teamwork-select"
                  value={hostProjectId}
                  onChange={(e) => setHostProjectId(e.target.value)}
                >
                  <option value="">{t("teamwork.field.selectProject")}</option>
                  {state.projects.map((project) => (
                    <option
                      key={project.id}
                      value={project.id}
                      disabled={project.provisional}
                    >
                      {project.name} ({project.id})
                      {project.provisional
                        ? ` · ${t("teamwork.host.provisional")}`
                        : project.host_connected
                          ? ` · ${t("teamwork.host.connected")}`
                          : ` · ${t("teamwork.host.disconnected")}`}
                    </option>
                  ))}
                </select>
              </div>

              {teamwork && (
                <div className="teamwork-card">
                  <div className="teamwork-member-sub">
                    {t("teamwork.general.sessionInfo", {
                      id: teamwork.teamwork_session_id,
                      status: teamwork.teamwork_session_status,
                    })}
                  </div>
                  <div className="teamwork-actions-end">
                    <button
                      type="button"
                      className="ghost-btn"
                      onClick={() => {
                        void dispatch({
                          type: "Attach",
                          value: teamwork.teamwork_session_id,
                        });
                        dismiss();
                      }}
                    >
                      {t("teamwork.general.openSession")}
                    </button>
                  </div>
                </div>
              )}

              <div className="teamwork-actions-end">
                <button
                  type="button"
                  className="primary-btn"
                  disabled={busy}
                  data-testid="teamwork-save-general"
                  onClick={() => void handleSaveGeneral()}
                >
                  {teamwork ? t("teamwork.action.save") : t("teamwork.action.create")}
                </button>
              </div>

              {teamwork && (
                <div className="teamwork-danger-zone">
                  <label className="teamwork-optin-check">
                    <input
                      type="checkbox"
                      checked={deleteSessionToo}
                      onChange={(e) => setDeleteSessionToo(e.target.checked)}
                    />
                    <span className="teamwork-member-sub">
                      {t("teamwork.delete.includeSession")}
                    </span>
                  </label>
                  <button
                    type="button"
                    className="ghost-btn danger-btn"
                    disabled={busy}
                    data-testid="teamwork-delete"
                    onClick={() => void handleDelete()}
                  >
                    {t("teamwork.action.delete")}
                  </button>
                </div>
              )}
            </div>
          </div>

          {/* Tab 2: Members */}
          <div
            id="tw-panel-members"
            role="tabpanel"
            aria-labelledby="tw-tab-members"
            className="teamwork-tabpanel"
            hidden={tab !== "members"}
          >
            {!teamwork ? (
              <div className="teamwork-card">{t("teamwork.members.createFirst")}</div>
            ) : (
              <div className="teamwork-stack">
                <div className="teamwork-card">
                  <div className="teamwork-card-header-row">
                    <strong>
                      {t("teamwork.members.boundHeading", { count: draftMembers.length })}
                    </strong>
                    <button
                      type="button"
                      className="rail-sec-action-btn"
                      title={t("teamwork.members.toggleAdd")}
                      aria-label={t("teamwork.members.toggleAdd")}
                      aria-expanded={showAddMember}
                      data-testid="teamwork-toggle-add-member"
                      onClick={() =>
                        setShowAddMember((v) => {
                          const next = !v;
                          if (next) void refreshTargetLists();
                          return next;
                        })
                      }
                    >
                      <Icon name={showAddMember ? "close" : "plus"} size={14} />
                    </button>
                  </div>
                  {showAddMember && (
                    <div className="teamwork-stack" data-testid="teamwork-add-member-panel">
                      <div className="teamwork-card-header-row">
                        <strong>{t("teamwork.members.addHeading")}</strong>
                        <button
                          type="button"
                          className="ghost-btn teamwork-refresh-btn"
                          disabled={refreshingTargets}
                          data-testid="teamwork-refresh-targets"
                          onClick={() => void refreshTargetLists()}
                        >
                          <Icon name="refresh" size={14} />
                          <span>
                            {refreshingTargets
                              ? t("teamwork.members.refreshing")
                              : t("teamwork.members.refresh")}
                          </span>
                        </button>
                      </div>
                      <div className="teamwork-grid-2">
                        <div className="teamwork-field">
                          <label className="teamwork-field-label" htmlFor="tw-pick-project">
                            {t("teamwork.members.project")}
                          </label>
                          <select
                            id="tw-pick-project"
                            className="teamwork-select"
                            value={pickerProjectId}
                            onChange={(e) => setPickerProjectId(e.target.value)}
                          >
                            {state.projects.map((p) => (
                              <option key={p.id} value={p.id}>
                                {p.name} ({p.id})
                              </option>
                            ))}
                          </select>
                        </div>
                        <div className="teamwork-field">
                          <label className="teamwork-field-label" htmlFor="tw-pick-session">
                            {t("teamwork.members.session")}
                          </label>
                          <select
                            id="tw-pick-session"
                            className="teamwork-select"
                            value={pickerSessionId}
                            onChange={(e) => setPickerSessionId(e.target.value)}
                          >
                            {candidateSessions.length === 0 ? (
                              <option value="">
                                {refreshingTargets
                                  ? t("teamwork.members.loadingSessions")
                                  : t("teamwork.members.noSessions")}
                              </option>
                            ) : (
                              candidateSessions.map((s) => (
                                <option key={s.id} value={s.id}>
                                  {s.agent === "orchestrator" ? "[orchestrator] " : ""}
                                  {s.title || s.id}
                                </option>
                              ))
                            )}
                          </select>
                        </div>
                      </div>
                      <div className="teamwork-grid-2">
                        <div className="teamwork-field">
                          <label className="teamwork-field-label" htmlFor="tw-pick-alias">
                            {t("teamwork.members.alias")}
                          </label>
                          <input
                            id="tw-pick-alias"
                            className="teamwork-input"
                            value={pickerAlias}
                            placeholder={t("teamwork.members.aliasPlaceholder")}
                            onChange={(e) => setPickerAlias(e.target.value)}
                          />
                        </div>
                        <div className="teamwork-field">
                          <label className="teamwork-field-label" htmlFor="tw-pick-role">
                            {t("teamwork.members.roleSummary")}
                          </label>
                          <input
                            id="tw-pick-role"
                            className="teamwork-input"
                            value={pickerRoleSummary}
                            placeholder={t("teamwork.members.rolePlaceholder")}
                            onChange={(e) => setPickerRoleSummary(e.target.value)}
                          />
                        </div>
                      </div>
                      {pickerProjectNeedsExternalSpeaker && pickerSessionId && (
                        <div className="teamwork-optin-banner" role="status">
                          {t("teamwork.members.autoExternalSpeakerHint")}
                        </div>
                      )}
                      <div className="teamwork-actions-end">
                        <button
                          type="button"
                          className="ghost-btn"
                          onClick={() => setShowAddMember(false)}
                        >
                          {t("common.cancel")}
                        </button>
                        <button
                          type="button"
                          className="ghost-btn"
                          data-testid="teamwork-add-member"
                          onClick={handleAddMember}
                        >
                          <Icon name="plus" size={14} />
                          <span>{t("teamwork.members.add")}</span>
                        </button>
                      </div>
                    </div>
                  )}
                  {draftMembers.length === 0 ? (
                    <span className="teamwork-member-sub">
                      {t("teamwork.members.empty")}
                    </span>
                  ) : (
                    draftMembers.map((member, idx) => {
                      const sessionInfo = state.sessions.find(
                        (s) => s.id === member.session_id,
                      );
                      const liveView = teamwork.members.find(
                        (m) => m.alias === member.alias,
                      );
                      return (
                        <div key={`${member.alias}:${member.session_id}`} className="teamwork-member-row">
                          <div className="teamwork-member-meta">
                            <strong>{member.alias}</strong>
                            {sessionInfo?.agent === "orchestrator" && (
                              <span className="teamwork-badge-orchestrator">
                                orchestrator
                              </span>
                            )}
                            <span className="teamwork-badge-status">
                              {liveView?.session_status ?? t("teamwork.members.pendingSave")}
                            </span>
                          </div>
                          <div className="teamwork-member-meta">
                            <span>
                              {sessionInfo?.title || member.session_id}
                            </span>
                            <span className="teamwork-member-sub">
                              {member.project_id} · {member.role_summary || "—"}
                            </span>
                          </div>
                          <div className="teamwork-actions-end">
                            <button
                              type="button"
                              className="ghost-btn"
                              onClick={() =>
                                setDraftMembers((prev) =>
                                  prev.filter((_, itemIdx) => itemIdx !== idx),
                                )
                              }
                            >
                              {t("teamwork.members.remove")}
                            </button>
                          </div>
                        </div>
                      );
                    })
                  )}
                </div>

                {projectNeedingOptIn.length > 0 && (
                  <div className="teamwork-optin-banner" role="status">
                    <div>
                      {t("teamwork.members.optInPrompt", {
                        projects: projectNeedingOptIn.join(", "),
                      })}
                    </div>
                  </div>
                )}

                <div className="teamwork-actions-end">
                  <button
                    type="button"
                    className="primary-btn"
                    disabled={busy}
                    data-testid="teamwork-save-members"
                    onClick={() => void handleSaveMembers()}
                  >
                    {t("teamwork.action.saveMembers")}
                  </button>
                </div>
              </div>
            )}
          </div>

          {/* Tab 3: Coordinator Agent & Permissions */}
          <div
            id="tw-panel-agent"
            role="tabpanel"
            aria-labelledby="tw-tab-agent"
            className="teamwork-tabpanel"
            hidden={tab !== "agent"}
          >
            {!teamwork ? (
              <div className="teamwork-stack">
                <div className="teamwork-field">
                  <label className="teamwork-field-label" htmlFor="tw-agent-select">
                    {t("teamwork.agent.coordinator")}
                  </label>
                  <select
                    id="tw-agent-select"
                    className="teamwork-select"
                    value={coordinatorSelection}
                    onChange={(e) => setCoordinatorSelection(e.target.value)}
                  >
                    <option value="">{t("teamwork.agent.defaultOrchestrator")}</option>
                    {mainAgents.map((agent) => (
                      <option
                        key={`${agent.name}:${agent.component ?? ""}`}
                        value={coordinatorOptionValue(agent)}
                      >
                        {agentLabel(agent.name)} ({agent.name}
                        {agent.component ? ` · ${agent.component.slice(0, 8)}` : ""})
                      </option>
                    ))}
                  </select>
                </div>
                <div className="teamwork-field">
                  <label className="teamwork-field-label" htmlFor="tw-mode-input">
                    {t("teamwork.agent.mode")}
                  </label>
                  <input
                    id="tw-mode-input"
                    className="teamwork-input"
                    value={coordinatorMode}
                    placeholder={t("teamwork.agent.modePlaceholder")}
                    onChange={(e) => setCoordinatorMode(e.target.value)}
                  />
                </div>
                <p className="teamwork-member-sub">
                  {t("teamwork.agent.createHint")}
                </p>
              </div>
            ) : (
              <OwnerSettings scope={{ kind: "session", id: teamwork.teamwork_session_id }} />
            )}
          </div>
        </div>
      </div>
    </NativeDialog>
  );
}
