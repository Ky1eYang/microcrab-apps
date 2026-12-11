import { useEffect, useId, useRef, useState } from "react";
import { t } from "../../i18n";
import { useAppDispatch, useAppSelector } from "../../state";
import type { PermissionProposalView, PermissionRequestView } from "../../client/types";
import { referenceLabel } from "../referenceLabels";
import { projectReferenceSlots, toolReferenceProjection } from "../toolReferences";
import { Payload } from "../Payload";
import { isRecord } from "../../client/permissions";

type ReviewItem =
  | { kind: "request"; key: string; value: PermissionRequestView }
  | { kind: "proposal"; key: string; value: PermissionProposalView };

function utf8Bytes(value: string): number {
  return new TextEncoder().encode(value).length;
}

function RequestItemBody({
  itemKey,
  value,
  now,
  reasonOpen,
  draftReason,
  validationError,
  onToggleReason,
  onChangeDraft,
  onClearError,
  onSetError,
}: {
  itemKey: string;
  value: PermissionRequestView;
  now: number;
  reasonOpen: boolean;
  draftReason: string;
  validationError: string | null;
  onToggleReason: (key: string) => void;
  onChangeDraft: (key: string, text: string) => void;
  onClearError: (key: string) => void;
  onSetError: (key: string, message: string) => void;
}) {
  const dispatch = useAppDispatch();
  const reasonInputId = useId();
  const reasonErrorId = useId();
  const serverNow = now + (value.serverClockOffsetMs ?? 0);
  const graceSeconds =
    value.phase === "review_grace"
      ? Math.max(0, Math.ceil((value.expires_at_ms - serverNow) / 1000))
      : 0;
  const localDeadline = value.localDeadlineMs ?? value.expires_at_ms;
  const expired = localDeadline <= now;
  const disabled = value.disabled || expired;
  const alwaysAllowScope = value.canAlwaysAllow
    ? t("permission.alwaysAllowScope", {
        tool: value.tool,
        agent: value.agent,
        mode: value.mode,
      })
    : null;

  const submitDenyWithReason = async () => {
    const normalized = draftReason.replace(/\r\n/g, "\n").trim();
    if (!normalized) {
      onSetError(itemKey, t("permission.reasonRequired"));
      return;
    }
    if (utf8Bytes(normalized) > 1024) {
      onSetError(itemKey, t("permission.reasonTooLong"));
      return;
    }
    onClearError(itemKey);
    await dispatch({
      type: "ReplyPermission",
      requestId: value.request_id,
      decision: "deny",
      userReason: normalized,
    });
  };

  return (
    <div className="permission-accordion-body">
      <p className="flow-card-meta">
        {value.session_id !== value.parent_session_id
          ? t("permission.childSession", {
              id: referenceLabel("session", value.session_id),
            })
          : t("permission.currentSession")}
      </p>
      <p className="flow-card-meta">
        {t(
          value.subject?.kind === "agent_init"
            ? "permission.initializationScope"
            : "permission.onceScope",
        )}
      </p>
      {alwaysAllowScope && (
        <p className="flow-card-meta" data-testid="permission-always-allow-scope">
          {alwaysAllowScope}
        </p>
      )}
      {value.confirmation && (
        <div
          className="inline-notice"
          role="status"
          data-testid="permission-confirmation-context"
          data-claim={value.confirmation.claim}
        >
          <strong>{t("permission.confirmationHeading")}</strong>
          <p>{value.confirmation.reason}</p>
          <p className="flow-card-meta">
            {t("permission.confirmationClaim", {
              claim: value.confirmation.claim,
            })}
          </p>
        </div>
      )}
      {value.review && (
        <p
          className="inline-notice"
          role="status"
          data-testid="permission-review"
          data-phase={value.phase}
        >
          {t("permission.reviewSuggestion", {
            action: t(`permission.action.${value.review.action}`),
            reason: value.review.reason,
          })}
          {value.phase === "review_grace" && (
            <span data-testid="permission-review-countdown">
              {t("permission.reviewCountdown", { seconds: graceSeconds })}
            </span>
          )}
        </p>
      )}
      {value.observer && (
        <p className="inline-notice" role="status">
          {t("permission.observer")}
        </p>
      )}
      {value.submitting && (
        <p
          className="inline-notice"
          role="status"
          data-testid="permission-submitting"
        >
          {t("permission.submitting")}
        </p>
      )}
      {expired && (
        <p className="inline-notice" role="status" data-tone="warn">
          {t("permission.expired")}
        </p>
      )}
      {isRecord(value.arguments) && Array.isArray(value.arguments.auto_allow) && value.arguments.auto_allow.length > 0 && (
        <div className="permission-auto-allow-summary" data-testid="permission-auto-allow-summary">
          <strong>{t("permission.delegatedAutoAllow")}</strong>
          <ul>
            {value.arguments.auto_allow.map((rule, idx) => (
              <li key={idx}>
                <code>{isRecord(rule) ? String(rule.tool ?? "") : String(rule)}</code>
              </li>
            ))}
          </ul>
        </div>
      )}
      <details className="flow-card-details">
        <summary>{t("permission.details")}</summary>
        <Payload
          value={{
            subject: value.subject,
            arguments: value.arguments,
          }}
          projection={
            value.subject?.kind === "agent_init"
              ? projectReferenceSlots(
                  { subject: value.subject, arguments: value.arguments },
                  (path) =>
                    path.length === 2 &&
                    (path[0] === "subject" || path[0] === "arguments") &&
                    path[1] === "component"
                      ? "digest"
                      : undefined,
                )
              : toolReferenceProjection(
                  { subject: value.subject, arguments: value.arguments },
                  value.presentation,
                  "arguments",
                  "arguments",
                )
          }
          testid="permission-request-payload"
          dialogTitle={`${t("permission.details")} · ${value.tool}`}
        />
      </details>

      {reasonOpen && (
        <div className="permission-reason-box" data-testid="permission-reason-box">
          <label htmlFor={reasonInputId} className="permission-reason-label">
            {t("permission.reasonLabel")}
          </label>
          <textarea
            id={reasonInputId}
            className="permission-reason-input"
            rows={2}
            value={draftReason}
            disabled={disabled}
            placeholder={t("permission.reasonPlaceholder")}
            aria-invalid={validationError ? "true" : undefined}
            aria-describedby={validationError ? reasonErrorId : undefined}
            onChange={(e) => {
              onChangeDraft(itemKey, e.target.value);
              if (validationError) onClearError(itemKey);
            }}
            onKeyDown={(e) => {
              if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
                e.preventDefault();
                void submitDenyWithReason();
              }
            }}
          />
          {validationError && (
            <p id={reasonErrorId} className="permission-reason-error" role="alert">
              {validationError}
            </p>
          )}
          <div className="settings-actions-row">
            <button
              type="button"
              className="primary-btn"
              disabled={disabled}
              data-testid="permission-submit-deny-reason"
              onClick={() => void submitDenyWithReason()}
            >
              {t("permission.confirmDenyWithReason")}
            </button>
            <button
              type="button"
              className="ghost-btn"
              disabled={disabled}
              onClick={() => onToggleReason(itemKey)}
            >
              {t("permission.cancelReason")}
            </button>
          </div>
        </div>
      )}

      <div className="settings-actions-row flow-card-actions permission-pinned-actions">
        <button
          className="primary-btn"
          type="button"
          disabled={disabled}
          onClick={() =>
            dispatch({
              type: "ReplyPermission",
              requestId: value.request_id,
              decision: "allow",
            })
          }
        >
          {t("permission.allowOnce")}
        </button>
        {value.canAlwaysAllow && (
          <button
            className="ghost-btn"
            type="button"
            disabled={disabled}
            title={alwaysAllowScope ?? undefined}
            data-testid="permission-always-allow-btn"
            onClick={() =>
              dispatch({
                type: "AlwaysAllowPermission",
                requestId: value.request_id,
              })
            }
          >
            {t("permission.alwaysAllow")}
          </button>
        )}
        <button
          className="ghost-btn"
          type="button"
          disabled={disabled}
          onClick={() =>
            dispatch({
              type: "ReplyPermission",
              requestId: value.request_id,
              decision: "deny",
            })
          }
        >
          {t("permission.deny")}
        </button>
        <button
          className="ghost-btn"
          type="button"
          disabled={disabled}
          aria-expanded={reasonOpen}
          data-testid="permission-deny-with-reason-btn"
          onClick={() => onToggleReason(itemKey)}
        >
          {t("permission.denyWithReason")}
        </button>
      </div>
    </div>
  );
}

function ProposalItemBody({
  value,
  now,
}: {
  value: PermissionProposalView;
  now: number;
}) {
  const dispatch = useAppDispatch();
  const serverNow = now + (value.serverClockOffsetMs ?? 0);
  const seconds = Math.max(0, Math.ceil((value.expires_at_ms - serverNow) / 1000));
  const disabled = value.disabled || seconds <= 0;

  return (
    <div className="permission-accordion-body">
      <p className="flow-card-meta">{t("permission.proposal.independent")}</p>
      <p className="flow-card-meta">
        {t("permission.proposal.scope", {
          session: value.session_id,
          agent: value.agent,
          mode: value.mode,
          tool: value.tool,
        })}
      </p>
      <p className="flow-card-meta" role="status">
        {t("permission.proposal.countdown", { seconds })}
      </p>
      {value.args.length > 0 && (
        <ul className="proposal-predicates">
          {value.args.map((predicate, index) => (
            <li key={`${predicate.pointer}:${index}`}>
              <code>{predicate.pointer || "/"}</code>{" "}
              <span>
                {predicate.matcher.kind}: <code>{predicate.matcher.value}</code>
              </span>
            </li>
          ))}
        </ul>
      )}
      {value.observer && (
        <p className="inline-notice" role="status">
          {t("permission.observer")}
        </p>
      )}
      <div className="settings-actions-row flow-card-actions permission-pinned-actions">
        <button
          className="ghost-btn"
          type="button"
          disabled={disabled}
          onClick={() =>
            void dispatch({
              type: "ReplyPermissionProposal",
              proposalId: value.proposal_id,
              accept: false,
            })
          }
        >
          {t("permission.proposal.decline")}
        </button>
        <button
          className="primary-btn"
          type="button"
          disabled={disabled}
          onClick={() =>
            void dispatch({
              type: "ReplyPermissionProposal",
              proposalId: value.proposal_id,
              accept: true,
            })
          }
        >
          {t("permission.proposal.accept")}
        </button>
      </div>
    </div>
  );
}

export function PermissionReviewPanel({
  requests,
  proposals = [],
}: {
  requests: PermissionRequestView[];
  proposals?: PermissionProposalView[];
}) {
  const focusedPermissionKey = useAppSelector((s) => s.focusedPermissionKey);
  const [now, setNow] = useState(Date.now());
  const items: ReviewItem[] = [
    ...requests.map((value) => ({
      kind: "request" as const,
      key: `request:${value.session_id}:${value.request_id}`,
      value,
    })),
    ...proposals.map((value) => ({
      kind: "proposal" as const,
      key: `proposal:${value.session_id}:${value.proposal_id}`,
      value,
    })),
  ];

  const [expandedKeys, setExpandedKeys] = useState<Record<string, boolean>>({});
  const [reasonOpenKeys, setReasonOpenKeys] = useState<Record<string, boolean>>({});
  const [reasonDrafts, setReasonDrafts] = useState<Record<string, string>>({});
  const [reasonErrors, setReasonErrors] = useState<Record<string, string | null>>({});
  const triggerRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const panelRef = useRef<HTMLElement>(null);
  const prevKeysRef = useRef<string[]>([]);

  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), 250);
    return () => clearInterval(id);
  }, []);

  // Deterministically preserve active/expanded state and advance focus when a settled item disappears.
  useEffect(() => {
    const currentKeys = items.map((item) => item.key);
    const prevKeys = prevKeysRef.current;
    prevKeysRef.current = currentKeys;
    if (currentKeys.length === 0) return;

    const settledPrevIndex = prevKeys.findIndex(
      (k) => !currentKeys.includes(k) && (expandedKeys[k] ?? prevKeys[0] === k),
    );
    if (settledPrevIndex >= 0) {
      const nextIndex = Math.min(settledPrevIndex, currentKeys.length - 1);
      const nextKey = currentKeys[nextIndex];
      setExpandedKeys((prev) => ({ ...prev, [nextKey]: true }));
      if (panelRef.current?.contains(document.activeElement) || document.activeElement === document.body) {
        triggerRefs.current.get(nextKey)?.focus();
      }
    }
  }, [items.map((i) => i.key).join("|")]);

  useEffect(() => {
    if (!focusedPermissionKey || items.length === 0) return;
    const targetKey =
      focusedPermissionKey === "__panel__" ? items[0].key : focusedPermissionKey;
    if (items.some((item) => item.key === targetKey)) {
      setExpandedKeys((prev) => ({ ...prev, [targetKey]: true }));
      triggerRefs.current.get(targetKey)?.focus();
    } else {
      panelRef.current?.focus();
    }
  }, [focusedPermissionKey]);

  const anyExpanded = items.some((item) => expandedKeys[item.key]);
  const isItemOpen = (item: ReviewItem, index: number) =>
    expandedKeys[item.key] ?? (!anyExpanded && index === 0);

  return (
    <section
      ref={panelRef}
      className="permission-review-panel"
      aria-label={t("permission.panel.title")}
      data-testid="permission-review-panel"
      tabIndex={-1}
    >
      <div className="permission-review-header">
        <span className="permission-review-title">{t("permission.panel.title")}</span>
        <span className="permission-review-count" data-testid="permission-review-count">
          {t("permission.panel.pendingCount", { count: items.length })}
        </span>
      </div>
      <div className="permission-review-scroll" data-testid="permission-review-scroll">
        {items.map((item, index) => {
          const open = isItemOpen(item, index);
          const isRequest = item.kind === "request";
          const headingText = isRequest
            ? `${t(
                item.value.subject?.kind === "agent_init"
                  ? "permission.initializationTitle"
                  : "permission.title",
              )} · ${
                item.value.subject?.kind === "agent_init"
                  ? referenceLabel("digest", item.value.subject.component)
                  : item.value.tool
              }`
            : `${t("permission.proposal.title")} · ${item.value.tool}`;
          const sourceLabel =
            item.value.session_id !== item.value.parent_session_id
              ? t("permission.childSession", {
                  id: referenceLabel("session", item.value.session_id),
                })
              : t("permission.currentSession");

          return (
            <article
              key={item.key}
              className={`flow-card permission-accordion-item${open ? " is-open" : ""}`}
              data-testid={isRequest ? "permission-request" : "permission-proposal"}
              data-request-id={isRequest ? item.value.request_id : undefined}
              data-proposal-id={!isRequest ? item.value.proposal_id : undefined}
              data-source-session-id={item.value.session_id}
              data-status={
                isRequest && (item.value.localDeadlineMs ?? item.value.expires_at_ms) <= now
                  ? "expired"
                  : item.value.submitting
                    ? "submitting"
                    : item.value.observer
                      ? "observer"
                      : "ready"
              }
              aria-busy={item.value.submitting || undefined}
            >
              <h3 className="permission-accordion-heading">
                <button
                  ref={(el) => {
                    if (el) triggerRefs.current.set(item.key, el);
                    else triggerRefs.current.delete(item.key);
                  }}
                  type="button"
                  className="permission-accordion-trigger"
                  aria-expanded={open}
                  onClick={() =>
                    setExpandedKeys((prev) => ({
                      ...prev,
                      [item.key]: !open,
                    }))
                  }
                >
                  <span className="permission-accordion-chevron" aria-hidden="true">
                    {open ? "▾" : "▸"}
                  </span>
                  <span className="permission-accordion-label">{headingText}</span>
                  <span className="permission-accordion-source">{sourceLabel}</span>
                </button>
              </h3>
              {open &&
                (isRequest ? (
                  <RequestItemBody
                    itemKey={item.key}
                    value={item.value}
                    now={now}
                    reasonOpen={!!reasonOpenKeys[item.key]}
                    draftReason={reasonDrafts[item.key] ?? ""}
                    validationError={reasonErrors[item.key] ?? null}
                    onToggleReason={(key) =>
                      setReasonOpenKeys((prev) => ({ ...prev, [key]: !prev[key] }))
                    }
                    onChangeDraft={(key, text) =>
                      setReasonDrafts((prev) => ({ ...prev, [key]: text }))
                    }
                    onClearError={(key) =>
                      setReasonErrors((prev) => ({ ...prev, [key]: null }))
                    }
                    onSetError={(key, msg) =>
                      setReasonErrors((prev) => ({ ...prev, [key]: msg }))
                    }
                  />
                ) : (
                  <ProposalItemBody value={item.value} now={now} />
                ))}
            </article>
          );
        })}
      </div>
    </section>
  );
}
