import { CommandError, type ApiClient } from "../../client/api";
import type { ClientToolController } from "../../client/client-tool-controller";
import { retainPermissionDecisions } from "../../client/permission-decisions";
import {
  canAlwaysAllowPermission,
  setSimpleToolRule,
  setSimpleToolRuleOverrides,
} from "../../client/permissions";
import type { SessionSocket } from "../../client/socket/session";
import type {
  AppState,
  ChildPermissionProjection,
  NativeEvent,
  PermissionProposal,
  PermissionRequest,
  PermissionRequests,
  PolicySnapshot,
} from "../../client/types";
import { t } from "../../i18n";

export interface PermissionControllerDeps {
  getState: () => AppState;
  update: (value: Partial<AppState>) => void;
  getLifecycle: () => number;
  getClientTools: () => ClientToolController;
  getSessionSocket: () => SessionSocket | null;
  getApi: () => ApiClient;
  supports: (method: string) => boolean;
  resetRoundLimits: (parent?: string | null) => void;
  toast: (text: string, kind?: string) => void;
}

/** Owns pending permission requests, proposals, optimistic submission locks, and decision projection. */
export class PermissionController {
  private permissionParent: string | null = null;
  private permissionRequests = new Map<string, PermissionRequest>();
  private permissionSettled = new Set<string>();
  private permissionProposals = new Map<string, PermissionProposal>();
  private proposalSettled = new Set<string>();
  private proposalSubmitting = new Set<string>();
  private permissionSubmitting = new Set<string>();
  private proposalTimers = new Map<string, number>();
  private requestDeadlines = new Map<string, number>();
  private requestExpiryTimers = new Map<string, number>();
  private serverClockOffsetMs = 0;
  private permissionSync = 0;
  private permissionEventVersion = 0;

  constructor(private readonly deps: PermissionControllerDeps) {}

  private clearProposalTimers() {
    for (const timer of this.proposalTimers.values()) clearTimeout(timer);
    this.proposalTimers.clear();
  }

  private clearRequestTimers() {
    for (const timer of this.requestExpiryTimers.values()) clearTimeout(timer);
    this.requestExpiryTimers.clear();
  }

  private recordRequestDeadline(request: PermissionRequest, serverNowMs?: number) {
    const existingTimer = this.requestExpiryTimers.get(request.request_id);
    if (existingTimer !== undefined) {
      clearTimeout(existingTimer);
      this.requestExpiryTimers.delete(request.request_id);
    }
    const remaining =
      request.phase === "review_grace"
        ? request.expires_at_ms - (Date.now() + this.serverClockOffsetMs)
        : request.expires_at_ms -
          (typeof serverNowMs === "number" && Number.isFinite(serverNowMs)
            ? serverNowMs
            : request.created_at_ms);
    const localDeadlineMs = Date.now() + remaining;
    this.requestDeadlines.set(request.request_id, localDeadlineMs);
    if (remaining > 0) {
      const timer = window.setTimeout(() => {
        this.requestExpiryTimers.delete(request.request_id);
        this.project();
      }, remaining + 20);
      this.requestExpiryTimers.set(request.request_id, timer);
    }
  }

  private scheduleProposalExpiry(proposal: PermissionProposal) {
    const existing = this.proposalTimers.get(proposal.proposal_id);
    if (existing !== undefined) clearTimeout(existing);
    const remaining = proposal.expires_at_ms - (Date.now() + this.serverClockOffsetMs);
    if (remaining <= 0) {
      this.permissionProposals.delete(proposal.proposal_id);
      this.proposalTimers.delete(proposal.proposal_id);
      return;
    }
    const timer = window.setTimeout(() => {
      this.proposalTimers.delete(proposal.proposal_id);
      if (this.permissionProposals.delete(proposal.proposal_id)) this.project();
    }, remaining + 20);
    this.proposalTimers.set(proposal.proposal_id, timer);
  }

  private calibrateServerClock(serverNowMs?: number) {
    if (typeof serverNowMs === "number" && Number.isFinite(serverNowMs)) {
      this.serverClockOffsetMs = serverNowMs - Date.now();
    }
  }

  get parent(): string | null {
    return this.permissionParent;
  }

  get syncVersion(): number {
    return this.permissionSync;
  }

  get eventVersion(): number {
    return this.permissionEventVersion;
  }

  projection() {
    const state = this.deps.getState();
    const clientTools = this.deps.getClientTools();
    const executor =
      state.connection === "ws" &&
      clientTools.canInteract &&
      clientTools.sessionId === state.sessionId;
    const requests = [...this.permissionRequests.values()].filter(
      (request) =>
        request.parent_session_id === state.sessionId &&
        !this.permissionSettled.has(request.request_id),
    );
    return requests.length
      ? {
          requests: requests.map((request) => {
            const localDeadlineMs =
              this.requestDeadlines.get(request.request_id) ?? request.expires_at_ms;
            const expired = localDeadlineMs <= Date.now();
            return {
              ...request,
              observer: !executor,
              submitting: this.permissionSubmitting.has(request.request_id),
              canAlwaysAllow:
                executor &&
                canAlwaysAllowPermission(request, this.deps.supports),
              serverClockOffsetMs: this.serverClockOffsetMs,
              localDeadlineMs,
              disabled:
                !executor ||
                this.permissionSubmitting.has(request.request_id) ||
                expired,
            };
          }),
        }
      : null;
  }

  proposalProjection() {
    const state = this.deps.getState();
    const clientTools = this.deps.getClientTools();
    const executor =
      state.connection === "ws" &&
      clientTools.canInteract &&
      clientTools.sessionId === state.sessionId;
    const serverNow = Date.now() + this.serverClockOffsetMs;
    return [...this.permissionProposals.values()]
      .filter(
        (proposal) =>
          proposal.parent_session_id === state.sessionId &&
          !this.proposalSettled.has(proposal.proposal_id) &&
          proposal.expires_at_ms > serverNow,
      )
      .map((proposal) => ({
        ...proposal,
        observer: !executor,
        submitting: this.proposalSubmitting.has(proposal.proposal_id),
        serverClockOffsetMs: this.serverClockOffsetMs,
        disabled:
          !executor ||
          this.proposalSubmitting.has(proposal.proposal_id) ||
          proposal.expires_at_ms <= serverNow,
      }));
  }

  project() {
    const state = this.deps.getState();
    this.deps.update({
      permissionProposals: this.proposalProjection(),
      transcript: {
        ...state.transcript,
        pendingPermission: this.projection(),
      },
    });
  }

  reset(parent: string | null = null) {
    this.clearProposalTimers();
    this.clearRequestTimers();
    this.requestDeadlines.clear();
    this.serverClockOffsetMs = 0;
    this.deps.update({ permissionDecisions: [] });
    this.deps.resetRoundLimits(parent);
    this.permissionParent = parent;
    this.permissionRequests.clear();
    this.permissionProposals.clear();
    this.proposalSettled.clear();
    this.proposalSubmitting.clear();
    this.permissionSettled.clear();
    this.permissionSubmitting.clear();
    this.permissionSync++;
  }

  /** Install the pending set delivered by the selected Session socket. An
   * argument-free call is the explicit RefreshPermissions control: reconnect
   * with its watermark and await the new subscribed pending set. */
  refresh(snapshot?: PermissionRequests | null): Promise<void> {
    const state = this.deps.getState();
    const parent = state.sessionId;
    if (!parent) return Promise.resolve();
    if (snapshot === undefined)
      return (
        this.deps.getSessionSocket()?.refresh().then(() => {}) ??
        Promise.resolve()
      );
    if (snapshot === null) {
      this.clearRequestTimers();
      this.requestDeadlines.clear();
      this.permissionRequests.clear();
      this.permissionProposals.clear();
      this.project();
      return Promise.resolve();
    }
    if (state.connection !== "ws" || snapshot.parent_session_id !== parent)
      return Promise.resolve();
    this.permissionSync++;
    this.calibrateServerClock(snapshot.server_now_ms);
    this.clearProposalTimers();
    this.clearRequestTimers();
    this.requestDeadlines.clear();
    const decisions = retainPermissionDecisions(
      state.permissionDecisions ?? [],
      snapshot.decisions ?? [],
      parent,
    );
    this.deps.update({ permissionDecisions: decisions });
    for (const decision of decisions)
      this.permissionSettled.add(decision.request_id);
    this.permissionRequests.clear();
    this.permissionProposals.clear();
    for (const result of snapshot.proposal_results ?? []) {
      if (result.status === "persisting" || result.status === "outcome_unknown")
        this.proposalSubmitting.add(result.proposal_id);
      else {
        this.proposalSettled.add(result.proposal_id);
        this.proposalSubmitting.delete(result.proposal_id);
      }
    }
    for (const proposal of snapshot.proposals ?? []) {
      if (
        proposal.parent_session_id === parent &&
        !this.proposalSettled.has(proposal.proposal_id)
      ) {
        this.permissionProposals.set(proposal.proposal_id, proposal);
        this.scheduleProposalExpiry(proposal);
      }
    }
    // Settled tombstones fence a pending set captured before its live settlement.
    for (const request of snapshot.requests ?? []) {
      if (
        request.parent_session_id === parent &&
        !this.permissionSettled.has(request.request_id)
      ) {
        this.permissionRequests.set(request.request_id, request);
        this.recordRequestDeadline(request, snapshot.server_now_ms);
      }
    }
    for (const requestId of this.permissionSubmitting) {
      if (!this.permissionRequests.has(requestId)) {
        this.permissionSubmitting.delete(requestId);
      }
    }
    this.project();
    return Promise.resolve();
  }

  async alwaysAllow(requestId: string): Promise<void> {
    const state = this.deps.getState();
    const clientTools = this.deps.getClientTools();
    const parent = state.sessionId;
    const request = this.permissionRequests.get(requestId);
    if (
      !parent ||
      !request ||
      request.parent_session_id !== parent ||
      this.permissionSettled.has(requestId)
    ) {
      throw Error(t("error.permission.ended"));
    }
    if (this.permissionSubmitting.has(requestId)) return;
    if (
      (this.requestDeadlines.get(requestId) ?? request.expires_at_ms) <=
      Date.now()
    ) {
      throw Error(t("error.permission.expired"));
    }
    if (
      state.connection !== "ws" ||
      !clientTools.canInteract ||
      clientTools.sessionId !== parent
    ) {
      throw Error(t("error.permission.observer"));
    }
    if (!canAlwaysAllowPermission(request, this.deps.supports)) {
      throw Error(t("error.permission.alwaysAllowUnavailable"));
    }
    const cycle = this.deps.getLifecycle();
    const ownerSessionId = request.owning_session_id ?? request.session_id;
    this.permissionSubmitting.add(requestId);
    this.project();
    try {
      const api = this.deps.getApi();
      if (ownerSessionId === request.parent_session_id) {
        const snapshot = await api.request<PolicySnapshot>(
          "permission.get",
          {},
          parent,
        );
        const next = setSimpleToolRule(
          snapshot.config,
          request.agent,
          request.mode,
          request.tool,
          "allow",
        );
        await api.request<PolicySnapshot>(
          "permission.set",
          {
            expected_revision: snapshot.revision,
            overrides: next.overrides,
            review: next.review,
            review_model: next.review_model ?? null,
            initialization: next.initialization ?? "allow",
          },
          parent,
        );
      } else {
        const projection = await api.request<ChildPermissionProjection>(
          "session.child.permission.get",
          { child_id: ownerSessionId },
          parent,
        );
        if (!projection.editable) {
          throw Error(t("error.permission.childReadOnly"));
        }
        const overrides = setSimpleToolRuleOverrides(
          projection.user_overrides,
          request.agent,
          request.mode,
          request.tool,
          "allow",
        );
        await api.request<ChildPermissionProjection>(
          "session.child.permission.set",
          {
            child_id: ownerSessionId,
            expected_revision: projection.revision,
            overrides,
            revoke_grant_ids: [],
          },
          parent,
        );
      }
      // Keep the prompt submitting; updating policy increments revision and wakes
      // Core's lineage_changed branch to re-admit and settle the pending Ask.
    } catch (error) {
      if (
        this.deps.getLifecycle() === cycle &&
        this.deps.getState().sessionId === parent
      ) {
        this.permissionSubmitting.delete(requestId);
        this.project();
      }
      throw error;
    }
  }

  async reply(requestId: string, decision: string, userReason?: string) {
    if (decision !== "allow" && decision !== "deny")
      throw Error(t("error.permission.onceOnly"));
    const state = this.deps.getState();
    const clientTools = this.deps.getClientTools();
    const parent = state.sessionId;
    const request = this.permissionRequests.get(requestId);
    const binding = clientTools.binding;
    if (
      !parent ||
      !request ||
      request.parent_session_id !== parent ||
      this.permissionSettled.has(requestId)
    )
      throw Error(t("error.permission.ended"));
    if (this.permissionSubmitting.has(requestId)) return;
    if ((this.requestDeadlines.get(requestId) ?? request.expires_at_ms) <= Date.now()) {
      throw Error(t("error.permission.expired"));
    }
    if (
      state.connection !== "ws" ||
      !clientTools.canInteract ||
      clientTools.sessionId !== parent
    )
      throw Error(t("error.permission.observer"));
    const normalizedReason =
      decision === "deny" && typeof userReason === "string"
        ? userReason.replace(/\r\n/g, "\n").trim()
        : "";
    const lease = binding?.lease_id;
    const cycle = this.deps.getLifecycle();
    this.permissionSubmitting.add(requestId);
    this.project();
    let outcomeUnknown = false;
    try {
      const result = await this.deps.getApi().request<{
        request_id: string;
        decision: string;
        remembered: boolean;
      }>(
        "permission.reply",
        {
          request_id: requestId,
          ...(lease ? { lease_id: lease } : {}),
          decision,
          ...(normalizedReason ? { user_reason: normalizedReason } : {}),
        },
        parent,
      );
      if (
        result.request_id !== requestId ||
        !["allow", "deny"].includes(result.decision) ||
        result.remembered !== false
      )
        throw new CommandError(
          "invalid_result",
          t("error.permission.unconfirmed"),
          false,
          true,
        );
      // Keep the request disabled until authoritative settlement/snapshot arrives.
      if (
        cycle === this.deps.getLifecycle() &&
        parent === this.deps.getState().sessionId
      ) {
        this.permissionSettled.add(requestId);
        this.permissionRequests.delete(requestId);
        this.project();
      }
    } catch (error) {
      outcomeUnknown = error instanceof CommandError && error.outcomeUnknown;
      if (outcomeUnknown) {
        const receipt = await this.deps
          .getApi()
          .request<{
            request_id: string;
            decision: string;
            remembered: boolean;
          }>(
            "client_tools.decision",
            { kind: "permission", request_id: requestId },
            parent,
          )
          .catch(() => null);
        if (
          cycle === this.deps.getLifecycle() &&
          parent === this.deps.getState().sessionId &&
          receipt?.request_id === requestId &&
          ["allow", "deny"].includes(receipt.decision) &&
          receipt.remembered === false
        ) {
          outcomeUnknown = false;
          this.permissionSettled.add(requestId);
          this.permissionRequests.delete(requestId);
          this.project();
          return;
        }
      }
      if (
        cycle === this.deps.getLifecycle() &&
        parent === this.deps.getState().sessionId
      ) {
        // No auto resend: refresh current authority after conflict/timeout/disconnect.
        this.project();
      }
      throw error;
    } finally {
      if (!outcomeUnknown) this.permissionSubmitting.delete(requestId);
      if (
        cycle === this.deps.getLifecycle() &&
        parent === this.deps.getState().sessionId
      )
        this.project();
    }
  }

  async replyProposal(proposalId: string, accept: boolean) {
    const state = this.deps.getState();
    const clientTools = this.deps.getClientTools();
    const parent = state.sessionId;
    const proposal = this.permissionProposals.get(proposalId);
    const binding = clientTools.binding;
    if (
      !parent ||
      !proposal ||
      proposal.parent_session_id !== parent ||
      this.proposalSettled.has(proposalId)
    )
      throw Error(t("error.permission.ended"));
    if (this.proposalSubmitting.has(proposalId)) return;
    if (
      state.connection !== "ws" ||
      !clientTools.canInteract ||
      clientTools.sessionId !== parent
    )
      throw Error(t("error.permission.observer"));
    if (proposal.expires_at_ms <= Date.now() + this.serverClockOffsetMs) {
      this.permissionProposals.delete(proposalId);
      this.project();
      return;
    }
    const cycle = this.deps.getLifecycle();
    this.proposalSubmitting.add(proposalId);
    this.project();
    let unknown = false;
    try {
      const result = await this.deps
        .getApi()
        .request<import("../../client/types").PermissionProposalResult>(
          "permission.proposal.reply",
          {
            proposal_id: proposalId,
            ...(binding?.lease_id ? { lease_id: binding.lease_id } : {}),
            accept,
          },
          parent,
        );
      if (
        cycle === this.deps.getLifecycle() &&
        parent === this.deps.getState().sessionId
      ) {
        if (result.status === "persisting" || result.status === "outcome_unknown")
          unknown = true;
        else {
          this.proposalSettled.add(proposalId);
          this.permissionProposals.delete(proposalId);
        }
      }
    } catch (error) {
      unknown = error instanceof CommandError && error.outcomeUnknown;
      if (unknown) {
        const receipt = await this.deps
          .getApi()
          .request<import("../../client/types").PermissionProposalResult>(
            "client_tools.decision",
            { kind: "permission_proposal", request_id: proposalId },
            parent,
          )
          .catch(() => null);
        if (
          cycle === this.deps.getLifecycle() &&
          parent === this.deps.getState().sessionId &&
          receipt?.proposal_id === proposalId &&
          ["accepted", "declined", "expired", "stale", "failed"].includes(
            receipt.status,
          )
        ) {
          unknown = false;
          this.proposalSettled.add(proposalId);
          this.permissionProposals.delete(proposalId);
          return;
        }
      }
      throw error;
    } finally {
      if (!unknown) this.proposalSubmitting.delete(proposalId);
      if (
        cycle === this.deps.getLifecycle() &&
        parent === this.deps.getState().sessionId
      )
        this.project();
    }
  }

  onPermissionRequested(request: PermissionRequest | undefined) {
    if (
      request?.parent_session_id === this.deps.getState().sessionId &&
      !this.permissionSettled.has(request.request_id)
    ) {
      if (request.phase !== "review_grace") {
        this.calibrateServerClock(request.created_at_ms);
      }
      this.permissionEventVersion++;
      this.permissionRequests.set(request.request_id, request);
      this.recordRequestDeadline(request);
      this.project();
    }
  }

  onProposalRequested(proposal: PermissionProposal) {
    if (
      proposal.parent_session_id === this.deps.getState().sessionId &&
      !this.proposalSettled.has(proposal.proposal_id)
    ) {
      this.calibrateServerClock(proposal.created_at_ms);
      this.permissionProposals.set(proposal.proposal_id, proposal);
      this.scheduleProposalExpiry(proposal);
      this.project();
    }
  }

  onProposalSettled(
    data: Extract<
      NativeEvent,
      { event: "permission.proposal.settled" }
    >["data"],
  ) {
    const timer = this.proposalTimers.get(data.proposal_id);
    if (timer !== undefined) {
      clearTimeout(timer);
      this.proposalTimers.delete(data.proposal_id);
    }
    this.proposalSettled.add(data.proposal_id);
    this.permissionProposals.delete(data.proposal_id);
    this.proposalSubmitting.delete(data.proposal_id);
    this.project();
    this.deps.toast(
      t(`permission.proposal.${data.status}`) +
        (data.reason ? ` · ${data.reason}` : ""),
    );
  }

  onPermissionSettled(
    settled: Extract<NativeEvent, { event: "permission.settled" }>["data"],
  ) {
    const state = this.deps.getState();
    if (settled.parent_session_id === state.sessionId) {
      this.deps.update({
        permissionDecisions: retainPermissionDecisions(
          state.permissionDecisions ?? [],
          [settled],
          state.sessionId,
        ),
      });
      this.permissionEventVersion++;
      if (settled.source === "review")
        this.deps.toast(
          t("permission.autoDecision", {
            action: t(`permission.action.${settled.decision}`),
            reason: settled.review_reason ?? settled.reason ?? "",
          }),
        );
      const timer = this.requestExpiryTimers.get(settled.request_id);
      if (timer !== undefined) {
        clearTimeout(timer);
        this.requestExpiryTimers.delete(settled.request_id);
      }
      this.requestDeadlines.delete(settled.request_id);
      this.permissionSettled.add(settled.request_id);
      this.permissionRequests.delete(settled.request_id);
      this.permissionSubmitting.delete(settled.request_id);
      this.project();
    }
  }
}
