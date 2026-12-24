export interface OpenDialogueSummary {
  dialogue_id: string;
  admitted_turn: number | null;
  chunks_received: number;
  forwarding_error?: string;
}

export interface TeamworkMemberView {
  alias: string;
  project_id: string;
  project_name: string | null;
  session_id: string;
  session_title: string | null;
  agent: string | null;
  mode: string | null;
  role_summary: string;
  enabled: boolean;
  available: boolean;
  diagnostic?: string | null;
  session_status: string;
  external_messaging_enabled: boolean;
  open_dialogues: OpenDialogueSummary[];
}

export interface TeamworkView {
  id: string;
  owner: string;
  name: string;
  description: string;
  host_project_id: string;
  host_project_name: string | null;
  host_connected: boolean;
  teamwork_session_id: string;
  teamwork_session_status: string;
  revision: number;
  created_at_ms: number;
  updated_at_ms: number;
  members: TeamworkMemberView[];
}

export interface TeamworkMemberInput {
  alias: string;
  project_id: string;
  session_id: string;
  role_summary: string;
  enabled: boolean;
}

export interface CreateTeamworkRequest {
  operation_id?: string;
  name: string;
  description?: string;
  host_project_id: string;
  component?: string;
  agent?: string;
  mode?: string;
  model_selection?: {
    provider_id: string;
    model: string;
    variant?: string;
  };
}

export interface UpdateTeamworkRequest {
  operation_id?: string;
  expected_revision: number;
  name?: string;
  description?: string;
  host_project_id?: string;
}

export interface ReplaceTeamworkMembersRequest {
  operation_id?: string;
  expected_revision: number;
  members: TeamworkMemberInput[];
  enable_project_external_messaging?: string[];
}

export function teamworkListPath(): string {
  return "api/v1/teamworks";
}

export function teamworkPath(teamworkId: string): string {
  return `api/v1/teamworks/${encodeURIComponent(teamworkId)}`;
}

export function teamworkMembersPath(teamworkId: string): string {
  return `api/v1/teamworks/${encodeURIComponent(teamworkId)}/members`;
}

export function teamworkCloseDialoguePath(
  teamworkId: string,
  dialogueId: string,
): string {
  return `api/v1/teamworks/${encodeURIComponent(teamworkId)}/dialogues/${encodeURIComponent(dialogueId)}/close`;
}
