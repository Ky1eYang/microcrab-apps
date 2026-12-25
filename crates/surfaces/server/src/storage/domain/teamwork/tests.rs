use super::*;

fn sample_record(owner: &str, id: &str, session_id: &str) -> TeamworkRecord {
    TeamworkRecord {
        version: TEAMWORK_RECORD_VERSION,
        id: id.into(),
        owner: owner.into(),
        name: "Cross-Repo Release Team".into(),
        description: "Coordinates core and frontend".into(),
        host_project_id: "proj_host".into(),
        teamwork_session_id: session_id.into(),
        members: vec![TeamworkMember {
            alias: "core_arch".into(),
            project_id: "proj_core".into(),
            session_id: "sess_core_root".into(),
            role_summary: "Rust Core Orchestrator".into(),
            speaker_identity: "tw_01234567_core_arch".into(),
            enabled: true,
        }],
        revision: 1,
        created_at_ms: 1000,
        updated_at_ms: 1000,
    }
}

#[test]
fn teamwork_record_validation_rejects_self_member_and_duplicates() {
    let mut rec = sample_record("alice", "tw_0123456789abcdef", "sess_tw");
    rec.members.push(TeamworkMember {
        alias: "CORE_ARCH".into(),
        project_id: "p2".into(),
        session_id: "s2".into(),
        role_summary: "".into(),
        speaker_identity: "tw_01234567_dup".into(),
        enabled: true,
    });
    assert!(rec.validate().is_err());

    rec.members.pop();
    rec.members[0].session_id = "sess_tw".into();
    assert!(rec.validate().is_err());
}
