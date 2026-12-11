import { Suspense, lazy, memo, useEffect, useMemo, type CSSProperties } from "react";
import { useAppDispatch, useAppSelector, useClientPlugins } from "../../state";
import {
  selectedSessionPlugin,
  sessionTabPlugins,
} from "../../plugins/session-tabs";
import { PluginsPage } from "../../plugins/PluginsPage";
import { PluginSurface } from "../../plugins/PluginSidebar";
import { TrajectoryView } from "../trajectory";
import { SubAgentDetailDialog } from "../popups/SubAgentDetailDialog";
import { Conversation } from "../conversation";
import { TeamworkMemberStrip } from "../teamwork/TeamworkMemberStrip";

const NativeStateViewer = lazy(() =>
  import("../state-viewer/NativeStateViewer").then(({ NativeStateViewer }) => ({
    default: NativeStateViewer,
  })),
);

const NativePromptViewer = lazy(() => import("../prompt-viewer/NativePromptViewer"));

export const ConversationPage = memo(function ConversationPage({
  active = true,
}: {
  active?: boolean;
}) {
  const plugins = useClientPlugins();
  const selected = useAppSelector((state) =>
    JSON.stringify({
      viewMode: state.viewMode,
      sessionId: state.sessionId,
      sessionPluginTab: state.sessionPluginTab,
      conversationWidth: state.conversationWidth,
      childOpen:
        state.popup.type === "subagentDetail" &&
        state.popup.parentId === state.sessionId,
    }),
  );
  const state = useMemo(() => JSON.parse(selected), [selected]);
  const tabs = sessionTabPlugins(
    plugins.registry?.getSnapshot() ?? [],
    (id) => plugins.registry?.isEnabled(id, state.sessionId) ?? false,
  );
  const activePlugin = selectedSessionPlugin(
    state.sessionPluginTab,
    state.sessionId,
    tabs,
  );
  const dispatch = useAppDispatch();
  useEffect(() => {
    if (state.sessionPluginTab && !activePlugin && !plugins.initializing)
      void dispatch({ type: "SelectViewTab", value: "chat" });
  }, [state.sessionPluginTab, activePlugin, plugins.initializing, dispatch]);
  const chat = !activePlugin && state.viewMode === "chat";
  const childOpen = state.childOpen;
  return (
    <div
      className="conversation-viewport"
      style={
        {
          "--chat-content-width": `${state.conversationWidth}px`,
        } as CSSProperties
      }
    >
      <div
        className="conversation-chat-pane"
        data-active={chat && !childOpen}
        style={
          chat && !childOpen
            ? {
                display: "flex",
                flexDirection: "column",
                height: "100%",
                flex: 1,
                minHeight: 0,
              }
            : { display: "none" }
        }
      >
        <TeamworkMemberStrip />
        <Conversation />
      </div>
      {!activePlugin && state.viewMode === "trajectory" && (
        <div style={{ display: childOpen ? "none" : "contents" }}>
          <TrajectoryView active={active && !childOpen} />
        </div>
      )}
      {!activePlugin && !childOpen && state.viewMode === "state" && (
        <Suspense fallback={null}>
          <NativeStateViewer sessionId={state.sessionId} active={active} />
        </Suspense>
      )}
      {!activePlugin && !childOpen && state.viewMode === "prompt" && (
        <Suspense fallback={null}>
          <NativePromptViewer sessionId={state.sessionId} active={active} />
        </Suspense>
      )}
      {active && !childOpen && state.sessionId && state.viewMode === "plugin-management" && (
        <PluginsPage layout="session" sessionId={state.sessionId} />
      )}
      {activePlugin && !childOpen && (
        <section
          className="client-plugin-panel"
          data-testid="session-plugin-panel"
        >
          <PluginSurface
            key={`${state.sessionId}:${activePlugin}`}
            pluginId={activePlugin}
            target="session-tab"
            visible={active}
          />
        </section>
      )}
      {childOpen && <SubAgentDetailDialog />}
    </div>
  );
});
