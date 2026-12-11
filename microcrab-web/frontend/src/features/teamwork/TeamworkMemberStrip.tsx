import "../../styles/teamwork.css";
import { t } from "../../i18n";
import { useAppFields } from "../../state";
import { Icon } from "../shared";

export function TeamworkMemberStrip() {
  const { state, dispatch } = useAppFields(["sessionId", "teamworks"]);
  const teamwork = state.teamworks.find(
    (item) => item.teamwork_session_id === state.sessionId,
  );
  if (!teamwork) return null;

  return (
    <section
      className="teamwork-member-strip"
      data-testid="teamwork-member-strip"
      aria-label={t("teamwork.strip.aria", { name: teamwork.name })}
    >
      <div className="teamwork-strip-identity">
        <span className="teamwork-strip-name">{teamwork.name}</span>
        <span
          className="teamwork-strip-host"
          title={
            teamwork.host_connected
              ? t("teamwork.host.connected")
              : t("teamwork.host.disconnected")
          }
        >
          <span
            className="teamwork-strip-dot"
            data-ok={teamwork.host_connected ? "true" : "false"}
          />
          <span>
            {t("teamwork.strip.host", {
              host: teamwork.host_project_name ?? teamwork.host_project_id,
            })}
          </span>
        </span>
      </div>

      <div className="teamwork-strip-members">
        {teamwork.members.length === 0 ? (
          <span className="teamwork-member-sub">{t("teamwork.strip.noMembers")}</span>
        ) : (
          teamwork.members.map((member) => (
            <div
              key={`${member.alias}:${member.session_id}`}
              className="teamwork-strip-pill"
              data-testid={`teamwork-strip-member-${member.alias}`}
            >
              <button
                type="button"
                className="teamwork-strip-member-btn"
                title={t("teamwork.strip.jumpTitle", {
                  session: member.session_title ?? member.session_id,
                })}
                onClick={() => void dispatch({ type: "Attach", value: member.session_id })}
              >
                <span
                  className="teamwork-strip-dot"
                  data-ok={
                    !member.available || member.session_status === "faulted"
                      ? "false"
                      : "true"
                  }
                />
                <span>{member.alias}</span>
                {member.agent === "orchestrator" && (
                  <span className="teamwork-badge-orchestrator">orchestrator</span>
                )}
              </button>
              {member.open_dialogues.map((dlg) => (
                <span key={dlg.dialogue_id} className="teamwork-strip-dialogue">
                  <span>
                    #{dlg.dialogue_id} · {dlg.chunks_received}
                  </span>
                  <button
                    type="button"
                    className="teamwork-strip-dialogue-close"
                    title={t("teamwork.dialogue.close")}
                    aria-label={t("teamwork.dialogue.close")}
                    onClick={() =>
                      void dispatch({
                        type: "CloseTeamworkDialogue",
                        teamworkId: teamwork.id,
                        dialogueId: dlg.dialogue_id,
                        alias: member.alias,
                      })
                    }
                  >
                    <Icon name="close" size={12} />
                  </button>
                </span>
              ))}
            </div>
          ))
        )}
      </div>

      <button
        type="button"
        className="ghost-btn"
        data-testid="teamwork-strip-settings"
        onClick={() =>
          void dispatch({
            type: "OpenTeamworkSettings",
            teamworkId: teamwork.id,
            tab: "members",
          })
        }
      >
        <Icon name="settings" size={14} />
        <span>{t("teamwork.settings.open")}</span>
      </button>
    </section>
  );
}
