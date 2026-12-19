import { CommandError, type ApiClient } from "../../client/api";
import { mergeDisplayMessage, readDisplayWindow } from "../../client/display-window";
import {
  mergeHistoryPage,
  retainLoadedMessages,
} from "../../client/loaded-messages";
import type {
  AppState,
  ChildPermissionProjection,
  ChildStatusEvent,
  NativeChildDetail,
  NativeChildSummary,
  NativeChildren,
  NativeDisplayBlockPage,
  NativeDisplayBlockSlice,
  NativeEvent,
  NativeExecutionContentPage,
  NativeSubscription,
  Permission,
} from "../../client/types";
import { t } from "../../i18n";

export interface SessionDetailsDeps {
  getState: () => AppState;
  update: (value: Partial<AppState>) => void;
  getLifecycle: () => number;
  getAttaching: () => number;
  getSubscription: () => NativeSubscription | null;
  getApi: () => ApiClient;
  supports: (method: string) => boolean;
  call: <T = any>(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
  ) => Promise<T>;
}

/** Manages child session listing/detail inspection, subagent display replay, and tool execution hydration. */
export class SessionDetailsController {
  private childRead = 0;
  private childrenRead = 0;
  private executionContentReads = new Set<string>();
  constructor(private readonly deps: SessionDetailsDeps) {}

  get currentChildRead(): number {
    return this.childRead;
  }

  bumpChildRead() {
    this.childRead++;
  }

  bumpAllReads() {
    this.childRead++;
    this.childrenRead++;
  }

  async loadChildren(append = false) {
    const state = this.deps.getState();
    const parent = state.sessionId;
    if (!parent || !this.deps.supports("session.children")) return;
    const ticket = ++this.childrenRead;
    const cycle = this.deps.getLifecycle();
    const cursor = append ? state.childList?.next_cursor : undefined;
    if (append && !cursor) return;
    this.deps.update({ childListLoading: true, childListError: null });
    try {
      const result = await this.deps
        .getApi()
        .request<NativeChildren>(
          "session.children",
          { limit: 100, cursor },
          parent,
        );
      if (
        ticket !== this.childrenRead ||
        cycle !== this.deps.getLifecycle() ||
        parent !== this.deps.getState().sessionId
      )
        return;
      if (result.parent_session_id !== parent)
        throw Error(t("error.subagent.listIdentityMismatch"));
      const children = append
        ? [
            ...(this.deps.getState().childList?.children ?? []),
            ...result.children,
          ]
        : result.children;
      this.deps.update({
        childList: {
          ...result,
          children: [
            ...new Map(children.map((child) => [child.id, child])).values(),
          ],
        },
      });
    } catch (error) {
      if (
        ticket === this.childrenRead &&
        cycle === this.deps.getLifecycle() &&
        parent === this.deps.getState().sessionId
      )
        this.deps.update({
          childListError:
            error instanceof Error ? error.message : String(error),
        });
    } finally {
      if (
        ticket === this.childrenRead &&
        parent === this.deps.getState().sessionId
      )
        this.deps.update({ childListLoading: false });
    }
  }

  async loadChild(child: string, append = false, enter = false) {
    const state = this.deps.getState();
    const parent = state.sessionId;
    if (!parent || !child)
      throw Error(t("error.subagent.missingIdentity"));
    if (append && state.popup.type !== "subagentDetail") return;
    const ticket = ++this.childRead;
    const cycle = this.deps.getLifecycle();
    const prior =
      state.popup.type === "subagentDetail" &&
      state.popup.parentId === parent &&
      state.popup.childId === child
        ? (state.popup.detail as NativeChildDetail | undefined)
        : undefined;
    if (append && prior?.next_cursor == null) return;
    this.deps.update({
      popup: {
        type: "subagentDetail",
        parentId: parent,
        childId: child,
        detail: prior,
        loading: true,
        error: null,
      },
    });
    try {
      let detail = await this.deps.getApi().request<NativeChildDetail>(
        "session.child",
        {
          child_id: child,
          limit: 100,
          before_cursor: append ? prior?.next_cursor : undefined,
          ...(append && prior?.history_view && prior.messages[0]
            ? {
                lineage: prior.history_view.lineage,
                before_message_id: prior.messages[0].id,
              }
            : {}),
        },
        parent,
      );
      const loadedPopup = this.deps.getState().popup;
      if (
        ticket !== this.childRead ||
        cycle !== this.deps.getLifecycle() ||
        parent !== this.deps.getState().sessionId ||
        loadedPopup.type !== "subagentDetail" ||
        loadedPopup.childId !== child
      )
        return;
      if (detail.parent_session_id !== parent || detail.id !== child)
        throw Error(t("error.subagent.detailIdentityMismatch"));
      let entryUnknown = false;
      if (enter && detail.interaction === "persistent") {
        const currentState = this.deps.getState();
        if (
          currentState.authSession?.authenticated &&
          !currentState.authRequired &&
          currentState.connection === "ws"
        ) {
          try {
            detail = await this.deps
              .getApi()
              .enterChild({ parentId: parent, childId: child }, new AbortController().signal);
          } catch (error) {
            if (error instanceof CommandError && error.outcomeUnknown) {
              entryUnknown = true;
            }
            // Keep the already-loaded read-only detail so inspecting a child
            // never loses its history when persistent re-entry is denied or unavailable.
          }
          const enteredPopup = this.deps.getState().popup;
          if (
            ticket !== this.childRead ||
            cycle !== this.deps.getLifecycle() ||
            parent !== this.deps.getState().sessionId ||
            enteredPopup.type !== "subagentDetail" ||
            enteredPopup.childId !== child
          )
            return;
        }
      }
      if (prior && append) {
        const merged = mergeHistoryPage(
          { ...prior, session: { id: child } },
          {
            items: detail.messages,
            history_view: detail.history_view,
            truncated: detail.messages_truncated === true,
            next_cursor: detail.next_cursor,
          },
        );
        if (!merged) throw Error(t("conversation.historyChanged"));
        detail.messages = merged.messages;
        detail.history_view = merged.history_view;
        detail.messages_truncated = merged.messages_truncated === true;
        detail.next_cursor = merged.next_cursor ?? null;
      } else if (prior) {
        const retained = retainLoadedMessages(
          { ...detail, session: { id: child }, history_gap: false },
          { ...prior, session: { id: child } },
        );
        if (retained.history_gap) throw Error(t("conversation.historyGap"));
        detail.messages = retained.messages;
        detail.history_view = retained.history_view;
        detail.messages_truncated = retained.messages_truncated === true;
        detail.next_cursor = retained.next_cursor ?? null;
      }
      const readyPopup = this.deps.getState().popup;
      if (
        ticket === this.childRead &&
        cycle === this.deps.getLifecycle() &&
        parent === this.deps.getState().sessionId &&
        readyPopup.type === "subagentDetail"
      )
        this.deps.update({
          popup: { ...readyPopup, detail, loading: false, entryUnknown },
        });
      void this.loadChildPermission(child);
      if (detail.display) void this.hydrateChildDisplay(detail, ticket, cycle);
    } catch (error) {
      const errorPopup = this.deps.getState().popup;
      if (
        ticket === this.childRead &&
        cycle === this.deps.getLifecycle() &&
        parent === this.deps.getState().sessionId &&
        errorPopup.type === "subagentDetail"
      )
        this.deps.update({
          popup: {
            ...errorPopup,
            loading: false,
            entryUnknown:
              enter && error instanceof CommandError && error.outcomeUnknown,
            error:
              error instanceof CommandError
                ? `${error.code}: ${error.message}`
                : error instanceof Error
                  ? error.message
                  : String(error),
          },
        });
    }
  }

  async hydrateExecution(event: NativeEvent) {
    const data = event.data as any;
    const executionId = data.execution_id,
      callId = data.call_id;
    if (
      !Number.isSafeInteger(executionId) ||
      executionId < 1 ||
      !callId ||
      !this.deps.supports("executions.content")
    )
      return;
    const id = event.session_id,
      route = this.deps.getAttaching(),
      cycle = this.deps.getLifecycle();
    const fields: ("arguments" | "result")[] = ["arguments"];
    if (["completed", "failed", "success", "result"].includes(data.phase))
      fields.push("result");
    await Promise.all(
      fields.map(async (field) => {
        const key = JSON.stringify([
          cycle,
          route,
          id,
          executionId,
          callId,
          field,
          data.phase,
        ]);
        if (this.executionContentReads.has(key)) return;
        this.executionContentReads.add(key);
        try {
          let page = await this.deps
            .getApi()
            .request<NativeExecutionContentPage>(
              "executions.content",
              { execution_id: executionId, field, cursor: 0, max_bytes: 65536 },
              id,
            );
          const active = () =>
            cycle === this.deps.getLifecycle() &&
            route === this.deps.getAttaching() &&
            id === this.deps.getState().sessionId;
          const valid = (value: NativeExecutionContentPage, cursor: number) =>
            value.session_id === id &&
            value.execution_id === executionId &&
            value.call_id === callId &&
            value.field === field &&
            value.cursor === cursor;
          if (!active() || !valid(page, 0)) return;
          // Cap background hydration; never present an incomplete prefix as the full payload.
          const first = page;
          let content = page.content;
          for (
            let count = 1;
            page.available &&
            page.next_cursor < first.end_cursor &&
            count < 64;
            count++
          ) {
            const cursor = page.next_cursor;
            if (cursor <= page.cursor) return;
            page = await this.deps
              .getApi()
              .request<NativeExecutionContentPage>(
                "executions.content",
                { execution_id: executionId, field, cursor, max_bytes: 65536 },
                id,
              );
            if (
              !active() ||
              !valid(page, cursor) ||
              !page.available ||
              page.source_hash !== first.source_hash ||
              page.end_cursor !== first.end_cursor
            )
              return;
            content += page.content;
          }
          page = { ...page, cursor: 0, content };
          const currentTranscript = this.deps.getState().transcript;
          const blocks = currentTranscript.blocks.map((block) => {
            if (
              block.sessionId !== id ||
              block.callId !== callId ||
              block.kind !== "tool"
            )
              return block;
            if (
              (block.executionId != null && block.executionId !== executionId) ||
              (block.displayExecutionId != null &&
                block.displayExecutionId !== executionId)
            )
              return block;
            const position = block.preview ?? block.position;
            if (
              !position ||
              position.epoch !== data.epoch ||
              position.turn !== data.turn ||
              position.round !== data.round
            )
              return block;
            if (
              block.preview &&
              block.preview.operationId !== (data.operation_id ?? null)
            )
              return block;
            const next = {
              ...block,
              executionId,
              canonicalContent: { ...block.canonicalContent, [field]: page },
            };
            if (page.available && page.next_cursor < page.end_cursor) {
              if (block.temporary) {
                if (field === "arguments")
                  next.tool = {
                    ...block.tool!,
                    input: t("execution.previewBounded"),
                  };
                else
                  next.payload = {
                    ...block.payload,
                    text: t("execution.previewBounded"),
                    structured: null,
                  };
              }
            } else if (
              page.available &&
              (block.temporary || (field === "result" && !block.payload.text))
            ) {
              let value: unknown = page.content;
              if (page.next_cursor >= page.end_cursor) {
                try {
                  value = JSON.parse(page.content);
                } catch {
                  /* Plain text is canonical too. */
                }
              }
              if (field === "arguments")
                next.tool = { ...block.tool!, input: value };
              else
                next.payload = {
                  ...block.payload,
                  text: page.content,
                  structured: typeof value === "string" ? null : value,
                };
            }
            return next;
          });
          this.deps.update({ transcript: { ...currentTranscript, blocks } });
        } catch {
          /* Live cards retain their truthful omitted preview; the detail reader can explicitly retry. */
        } finally {
          this.executionContentReads.delete(key);
        }
      }),
    );
  }

  async hydrateChildDisplay(detail: NativeChildDetail, ticket: number, cycle: number) {
    const parent = detail.parent_session_id;
    const child = detail.id;
    const lineage = detail.history_view?.lineage;
    const subscription = this.deps.getSubscription();
    const active = () => {
      const state = this.deps.getState();
      return this.childRead === ticket && this.deps.getLifecycle() === cycle &&
        this.deps.getSubscription() === subscription && state.sessionId === parent &&
        state.popup.type === "subagentDetail" && state.popup.childId === child &&
        state.popup.detail?.history_view?.lineage === lineage;
    };
    if (!detail.display || !lineage || !subscription || !active() || !this.deps.supports("display.blocks")) return;
    const messageIds = detail.messages.map((message) => message.id);
    const collected = new Map<string, NativeDisplayBlockSlice>();
    const update = (coverage: "available" | "unavailable", evidence?: NativeDisplayBlockPage["messages"]) => {
      const popup = this.deps.getState().popup;
      if (active() && popup.type === "subagentDetail" && popup.detail)
        this.deps.update({ popup: { ...popup, detail: { ...popup.detail,
          messages: popup.detail.messages.map((message) => mergeDisplayMessage(message, evidence?.[message.id])),
          display_blocks: [...collected.values()], display_coverage: coverage } } });
    };
    try {
      for (let start = 0; active() && start < messageIds.length; start += 64) {
        await readDisplayWindow(lineage, active,
          (cursor) => this.deps.call<NativeDisplayBlockPage>("display.blocks", {
            child_session_id: child, history_lineage: lineage,
            message_ids: messageIds.slice(start, start + 64), cursor,
          }, parent),
          (blocks, coverage, evidence) => {
            for (const block of blocks) collected.set(block.block.block_id, block);
            update(coverage, evidence);
          },
        );
      }
    } catch {
      update("unavailable");
    }
  }

  onChildStatus(status: ChildStatusEvent) {
    const state = this.deps.getState();
    const parent = state.sessionId;
    if (!parent || status.parent_session_id !== parent) return;
    const existingList = state.childList?.parent_session_id === parent
      ? state.childList
      : { parent_session_id: parent, children: [], next_cursor: null, limit: 100 };
    const existingIdx = existingList.children.findIndex((c) => c.id === status.child_id);
    const prev = existingIdx >= 0 ? existingList.children[existingIdx] : undefined;
    const updatedRow: NativeChildSummary = {
      ...(prev ?? {
        id: status.child_id,
        name: status.target ?? status.name ?? status.child_id,
        status: status.status,
        availability: "persisted",
      }),
      name: status.target ?? status.name ?? prev?.name ?? status.child_id,
      status: status.status,
      ...(status.interaction !== undefined ? { interaction: status.interaction } : {}),
      ...(status.accepts_user_input !== undefined
        ? { accepts_user_input: status.accepts_user_input }
        : {}),
      ...(status.editable !== undefined ? { editable: status.editable } : {}),
      ...(status.controlling_session_id !== undefined
        ? { controlling_session_id: status.controlling_session_id }
        : {}),
      ...(status.history_path !== undefined
        ? { history_path: status.history_path }
        : {}),
    };
    const nextChildren = [...existingList.children];
    if (existingIdx >= 0) nextChildren[existingIdx] = updatedRow;
    else nextChildren.unshift(updatedRow);
    const patch: Partial<AppState> = {
      childList: { ...existingList, children: nextChildren },
    };
    if (
      state.popup.type === "subagentDetail" &&
      state.popup.parentId === parent &&
      state.popup.childId === status.child_id
    ) {
      patch.popup = {
        ...state.popup,
        ...(state.popup.detail
          ? {
              detail: {
                ...state.popup.detail,
                status: status.status,
                ...(status.interaction !== undefined ? { interaction: status.interaction } : {}),
                ...(status.accepts_user_input !== undefined
                  ? { accepts_user_input: status.accepts_user_input }
                  : {}),
                ...(status.editable !== undefined ? { editable: status.editable } : {}),
              },
            }
          : {}),
        ...(state.popup.childPermission
          ? {
              childPermission: {
                ...state.popup.childPermission,
                status: status.status,
                ...(status.editable !== undefined
                  ? { editable: status.editable }
                  : {}),
              },
            }
          : {}),
      };
    }
    this.deps.update(patch);
  }

  onChildPermissionUpdated(projection: ChildPermissionProjection) {
    const state = this.deps.getState();
    const popup = state.popup;
    if (
      popup.type !== "subagentDetail" ||
      popup.parentId !== projection.parent_session_id ||
      popup.childId !== projection.child_id
    )
      return;
    this.deps.update({
      popup: {
        ...popup,
        childPermission: projection,
        childPermissionLoading: false,
        childPermissionError: null,
        ...(popup.detail
          ? { detail: { ...popup.detail, editable: projection.editable } }
          : {}),
      },
    });
  }

  async loadChildPermission(childId: string) {
    const state = this.deps.getState();
    const parent = state.sessionId;
    if (!parent || !childId || !this.deps.supports("session.child.permission.get")) return;
    const cycle = this.deps.getLifecycle();
    const popup = state.popup;
    if (popup.type === "subagentDetail" && popup.childId === childId) {
      this.deps.update({
        popup: {
          ...popup,
          childPermissionLoading: true,
          childPermissionError: null,
        },
      });
    }
    try {
      const projection = await this.deps
        .getApi()
        .request<ChildPermissionProjection>(
          "session.child.permission.get",
          { child_id: childId },
          parent,
        );
      const curPopup = this.deps.getState().popup;
      if (
        cycle !== this.deps.getLifecycle() ||
        parent !== this.deps.getState().sessionId ||
        curPopup.type !== "subagentDetail" ||
        curPopup.childId !== childId
      )
        return;
      this.deps.update({
        popup: {
          ...curPopup,
          childPermission: projection,
          childPermissionLoading: false,
          childPermissionError: null,
          childPermissionSaved: false,
        },
      });
    } catch (error) {
      const curPopup = this.deps.getState().popup;
      if (
        cycle !== this.deps.getLifecycle() ||
        parent !== this.deps.getState().sessionId ||
        curPopup.type !== "subagentDetail" ||
        curPopup.childId !== childId
      )
        return;
      this.deps.update({
        popup: {
          ...curPopup,
          childPermissionLoading: false,
          childPermissionError:
            error instanceof CommandError
              ? `${error.code}: ${error.message}`
              : error instanceof Error
                ? error.message
                : String(error),
        },
      });
    }
  }

  async saveChildPermission(
    childId: string,
    expectedRevision: number,
    overrides: Permission[],
    revokeGrantIds: string[],
  ) {
    const state = this.deps.getState();
    const parent = state.sessionId;
    if (!parent || !childId) return;
    const cycle = this.deps.getLifecycle();
    const popup = state.popup;
    if (popup.type === "subagentDetail" && popup.childId === childId) {
      this.deps.update({
        popup: {
          ...popup,
          childPermissionSaving: true,
          childPermissionError: null,
          childPermissionSaved: false,
        },
      });
    }
    try {
      const projection = await this.deps
        .getApi()
        .request<ChildPermissionProjection>(
          "session.child.permission.set",
          {
            child_id: childId,
            expected_revision: expectedRevision,
            overrides,
            revoke_grant_ids: revokeGrantIds,
          },
          parent,
        );
      const curPopup = this.deps.getState().popup;
      if (
        cycle !== this.deps.getLifecycle() ||
        parent !== this.deps.getState().sessionId ||
        curPopup.type !== "subagentDetail" ||
        curPopup.childId !== childId
      )
        return;
      this.deps.update({
        popup: {
          ...curPopup,
          childPermission: projection,
          childPermissionSaving: false,
          childPermissionError: null,
          childPermissionSaved: true,
        },
      });
    } catch (error) {
      const curPopup = this.deps.getState().popup;
      if (
        cycle !== this.deps.getLifecycle() ||
        parent !== this.deps.getState().sessionId ||
        curPopup.type !== "subagentDetail" ||
        curPopup.childId !== childId
      )
        return;
      this.deps.update({
        popup: {
          ...curPopup,
          childPermissionSaving: false,
          childPermissionSaved: false,
          childPermissionError:
            error instanceof CommandError
              ? `${error.code}: ${error.message}`
              : error instanceof Error
                ? error.message
                : String(error),
        },
      });
    }
  }
}
