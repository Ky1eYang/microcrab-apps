import { useEffect, useState } from "react";
import { t } from "../../i18n";
import { useAppDispatch } from "../../state";
import type { ChildPermissionProjection, Permission, PermissionAction } from "../../client/types";

export function ChildPermissionPanel({
  childId,
  projection,
  loading,
  saving,
  saved,
  error,
}: {
  childId: string;
  projection: ChildPermissionProjection | null | undefined;
  loading?: boolean;
  saving?: boolean;
  saved?: boolean;
  error?: string | null;
}) {
  const dispatch = useAppDispatch();
  const [draftOverrides, setDraftOverrides] = useState<Permission[]>([]);
  const [revokedIds, setRevokedIds] = useState<Set<string>>(new Set());
  const [newTool, setNewTool] = useState("");
  const [newAction, setNewAction] = useState<PermissionAction>("deny");

  useEffect(() => {
    if (!projection) return;
    setDraftOverrides(projection.user_overrides ?? []);
    setRevokedIds(
      new Set(
        (projection.delegated_grants ?? [])
          .filter((g) => g.revoked)
          .map((g) => g.grant_id),
      ),
    );
  }, [projection?.revision, projection?.child_id]);

  if (loading && !projection) {
    return (
      <section className="child-permission-panel" data-testid="child-permission-panel">
        <p role="status">{t("childPermission.loading")}</p>
      </section>
    );
  }

  if (!projection) {
    return (
      <section className="child-permission-panel" data-testid="child-permission-panel">
        {error ? (
          <p className="inline-notice" data-tone="danger" role="alert">
            {error}
          </p>
        ) : (
          <p role="status">{t("childPermission.unavailable")}</p>
        )}
        <button
          type="button"
          className="ghost-btn"
          onClick={() => void dispatch({ type: "LoadChildPermission", childId })}
        >
          {t("promptViewer.retry")}
        </button>
      </section>
    );
  }

  const editable = projection.editable;
  const newlyRevokedIds = [...revokedIds].filter(
    (id) =>
      !(projection.delegated_grants ?? []).find((g) => g.grant_id === id && g.revoked),
  );
  const overridesChanged =
    JSON.stringify(draftOverrides) !== JSON.stringify(projection.user_overrides ?? []);
  const dirty = overridesChanged || newlyRevokedIds.length > 0;

  return (
    <section
      className="child-permission-panel"
      data-testid="child-permission-panel"
      aria-label={t("childPermission.title")}
    >
      <div className="child-permission-header">
        <div>
          <strong>{t("childPermission.title")}</strong>
          <p className="flow-card-meta" data-testid="child-permission-controller">
            {t("childPermission.controllingSession", {
              id: projection.controlling_session_id,
              revision: projection.revision,
            })}
          </p>
        </div>
        <span
          className="status-chip"
          data-testid="child-permission-editability"
          data-editable={editable ? "true" : "false"}
        >
          {t(editable ? "childPermission.editable" : "childPermission.readOnlyFinished")}
        </span>
      </div>

      {error && (
        <div className="inline-notice" data-tone="danger" role="alert" data-testid="child-permission-error">
          <span>{error}</span>
          <button
            type="button"
            className="ghost-btn"
            onClick={() => void dispatch({ type: "LoadChildPermission", childId })}
          >
            {t("childPermission.reload")}
          </button>
        </div>
      )}

      {saved && !error && (
        <p className="inline-notice" role="status" data-testid="child-permission-saved">
          {t("childPermission.saved", { revision: projection.revision })}
        </p>
      )}

      <div className="child-permission-section">
        <h4>{t("childPermission.effective")}</h4>
        <pre className="permission-json-preview" data-testid="child-effective-permissions">
          {JSON.stringify(projection.effective_permissions, null, 2)}
        </pre>
      </div>

      <details className="flow-card-details">
        <summary>{t("childPermission.inherited")}</summary>
        <pre className="permission-json-preview">
          {JSON.stringify(projection.inherited_rules ?? {}, null, 2)}
        </pre>
      </details>

      <div className="child-permission-section" data-testid="child-delegated-grants">
        <h4>{t("childPermission.delegatedGrants")}</h4>
        {projection.delegated_grants.length === 0 ? (
          <p className="flow-card-meta">{t("childPermission.noGrants")}</p>
        ) : (
          <ul className="child-permission-list">
            {projection.delegated_grants.map((grant) => {
              const markedRevoked = revokedIds.has(grant.grant_id);
              return (
                <li key={grant.grant_id} className="child-permission-row" data-grant-id={grant.grant_id}>
                  <div>
                    <code>{grant.grant_id}</code> · {grant.target_agent} / {grant.target_mode}{" "}
                    ({grant.rules.map((r) => r.tool?.value ?? "*").join(", ")})
                    {markedRevoked && (
                      <span className="status-chip">{t("childPermission.revoked")}</span>
                    )}
                  </div>
                  {editable && !grant.revoked && (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={saving}
                      data-testid={`revoke-grant-${grant.grant_id}`}
                      onClick={() =>
                        setRevokedIds((prev) => {
                          const next = new Set(prev);
                          if (next.has(grant.grant_id)) next.delete(grant.grant_id);
                          else next.add(grant.grant_id);
                          return next;
                        })
                      }
                    >
                      {t(markedRevoked ? "childPermission.undoRevoke" : "childPermission.revokeGrant")}
                    </button>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </div>

      <div className="child-permission-section" data-testid="child-user-overrides">
        <h4>{t("childPermission.userOverrides")}</h4>
        {draftOverrides.length === 0 ? (
          <p className="flow-card-meta">{t("childPermission.noOverrides")}</p>
        ) : (
          <ul className="child-permission-list">
            {draftOverrides.map((rule, idx) => (
              <li key={`${rule.tool?.value ?? "*"}:${rule.action}:${idx}`} className="child-permission-row">
                <span>
                  <code>{rule.tool?.value ?? "*"}</code> →{" "}
                  <strong>{t(`permission.action.${rule.action}`)}</strong>
                </span>
                {editable && (
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={saving}
                    onClick={() =>
                      setDraftOverrides((prev) => prev.filter((_, i) => i !== idx))
                    }
                  >
                    {t("permission.predicates.removeRule")}
                  </button>
                )}
              </li>
            ))}
          </ul>
        )}

        {editable && (
          <div className="child-override-editor">
            <input
              type="text"
              value={newTool}
              disabled={saving}
              placeholder={t("childPermission.toolPlaceholder")}
              aria-label={t("permission.predicates.tool")}
              data-testid="child-override-tool-input"
              onChange={(e) => setNewTool(e.target.value)}
            />
            <select
              value={newAction}
              disabled={saving}
              aria-label={t("permission.predicates.action")}
              data-testid="child-override-action-select"
              onChange={(e) => setNewAction(e.target.value as PermissionAction)}
            >
              <option value="allow">{t("permission.action.allow")}</option>
              <option value="ask">{t("permission.action.ask")}</option>
              <option value="deny">{t("permission.action.deny")}</option>
            </select>
            <button
              type="button"
              className="ghost-btn"
              disabled={saving || !newTool.trim()}
              data-testid="child-override-add-btn"
              onClick={() => {
                const tool = newTool.trim();
                if (!tool) return;
                setDraftOverrides((prev) => [
                  ...prev,
                  { tool: { kind: "exact", value: tool }, action: newAction },
                ]);
                setNewTool("");
              }}
            >
              {t("permission.predicates.addRule")}
            </button>
          </div>
        )}
      </div>

      {editable && (
        <div className="settings-actions-row">
          <button
            type="button"
            className="primary-btn"
            disabled={saving || !dirty}
            data-testid="child-permission-save-btn"
            onClick={() =>
              void dispatch({
                type: "SaveChildPermission",
                childId,
                expectedRevision: projection.revision,
                overrides: draftOverrides,
                revokeGrantIds: newlyRevokedIds,
              })
            }
          >
            {t(saving ? "childPermission.saving" : "childPermission.save")}
          </button>
        </div>
      )}

      <div className="child-permission-section" data-testid="child-recorded-decisions">
        <h4>{t("childPermission.recordedDecisions")}</h4>
        {projection.recorded_decisions.length === 0 ? (
          <p className="flow-card-meta">{t("childPermission.noDecisions")}</p>
        ) : (
          <ul className="child-permission-list">
            {projection.recorded_decisions.map((decision) => (
              <li key={decision.request_id} className="child-decision-item">
                <div>
                  <code>{decision.tool || decision.request_id}</code> ·{" "}
                  <strong>{t(`permission.action.${decision.decision}`)}</strong>
                  {decision.reason ? ` · ${decision.reason}` : ""}
                </div>
                {decision.user_reason && (
                  <div className="child-decision-user-reason" data-testid="decision-user-reason">
                    {t("permission.userDenialReason", { reason: decision.user_reason })}
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}
