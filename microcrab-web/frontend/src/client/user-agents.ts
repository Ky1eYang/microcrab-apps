import type { PersonalLibraryQuota } from "./library";
import type { AgentPromptOverrides } from "./types";

export type UserAgentSource = "shared_root" | "shared_root_ref" | "personal";

export interface UserAgentProbeMode {
  name: string;
  role: string;
  description?: string;
  prompt?: string;
}

export interface UserAgentProbeAgent {
  name: string;
  description?: string;
  modes: UserAgentProbeMode[];
  prompt_overrides?: AgentPromptOverrides;
}

export interface UserAgentProbe {
  healthy: boolean | null;
  abi_version?: string;
  declared_imports: string[];
  capabilities: string[];
  agents: UserAgentProbeAgent[];
  failure_phase?: string;
  failure_code?: string;
  diagnostic?: string;
}

export interface UserAgentItem {
  sha256: string;
  filename: string;
  source: UserAgentSource;
  enabled: boolean;
  restore_only: boolean;
  bytes: number;
  charged_bytes: number;
  shared_root_filename?: string;
  configured_name?: string;
  missing: boolean;
  probe: UserAgentProbe;
}

export interface UserAgentsListResponse {
  items: UserAgentItem[];
  quota: PersonalLibraryQuota;
}

export interface UserAgentProbeOneResponse {
  item: UserAgentItem;
}

export interface UserAgentUploadResponse {
  entry: UserAgentItem;
  probe: UserAgentProbe;
  deduplicated: boolean;
  charged_bytes: number;
  quota: PersonalLibraryQuota;
}

export interface UserAgentToggleResponse {
  item: UserAgentItem;
  quota: PersonalLibraryQuota;
}

export interface UserAgentDeleteResponse {
  deleted: boolean;
  sha256: string;
  quota: PersonalLibraryQuota;
}

export function userAgentsPath(
  userId: string,
  opts?: { filename?: string; projectId?: string },
): string {
  const query = new URLSearchParams();
  if (opts?.filename?.trim()) query.set("filename", opts.filename.trim());
  if (opts?.projectId?.trim()) query.set("project_id", opts.projectId.trim());
  const qs = query.toString();
  return `api/v1/users/${encodeURIComponent(userId)}/agents${qs ? `?${qs}` : ""}`;
}

export function userAgentsProbePath(userId: string, projectId?: string): string {
  const query = new URLSearchParams();
  if (projectId?.trim()) query.set("project_id", projectId.trim());
  const qs = query.toString();
  return `api/v1/users/${encodeURIComponent(userId)}/agents/probe${qs ? `?${qs}` : ""}`;
}

export function userAgentPath(userId: string, digest: string): string {
  return `api/v1/users/${encodeURIComponent(userId)}/agents/${encodeURIComponent(digest)}`;
}

export function userAgentProbePath(
  userId: string,
  digest: string,
  projectId?: string,
): string {
  const query = new URLSearchParams();
  if (projectId?.trim()) query.set("project_id", projectId.trim());
  const qs = query.toString();
  return `api/v1/users/${encodeURIComponent(userId)}/agents/${encodeURIComponent(digest)}/probe${qs ? `?${qs}` : ""}`;
}
