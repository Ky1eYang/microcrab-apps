import { Suspense, lazy, memo, useEffect, useMemo, type CSSProperties } from "react";
import { useAppDispatch, useAppSelector, useClientPlugins } from "../../state";
import {
  selectedSessionPlugin,
  sessionTabPlugins,
} from "../../plugins/session-tabs";
import { Conversation } from "../conversation";
import { TeamworkMemberStrip } from "../teamwork/TeamworkMemberStrip";

const PluginsPage = lazy(() =>
  import("../../plugins/PluginsPage").then((m) => ({ default: m.PluginsPage })),
);
const PluginSurface = lazy(() =>
  import("../../plugins/PluginSidebar").then((m) => ({ default: m.PluginSurface })),
);
const TrajectoryView = lazy(() =>
  import("../trajectory").then((m) => ({ default: m.TrajectoryView })),
);
const SubAgentDetailDialog = lazy(() =>
  import("../popups/SubAgentDetailDialog").then((m) => ({ default: m.SubAgentDetailDialog })),
);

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
          <Suspense fallback={null}>
            <TrajectoryView active={active && !childOpen} />
          </Suspense>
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
        <Suspense fallback={null}>
          <PluginsPage layout="session" sessionId={state.sessionId} />
        </Suspense>
      )}
      {activePlugin && !childOpen && (
        <section
          className="client-plugin-panel"
          data-testid="session-plugin-panel"
        >
          <Suspense fallback={null}>
            <PluginSurface
              key={`${state.sessionId}:${activePlugin}`}
              pluginId={activePlugin}
              target="session-tab"
              visible={active}
            />
          </Suspense>
        </section>
      )}
      {childOpen && (
        <Suspense fallback={null}>
          <SubAgentDetailDialog />
        </Suspense>
      )}
    </div>
  );
});
